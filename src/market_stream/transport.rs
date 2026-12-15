use super::{
    AUTH_INTERVAL, MAX_COMMAND_BYTES, MarketStreamControl, MarketStreamError, MarketStreamFrame,
    MarketStreamSession, ResetReason,
};
use crate::{
    AppState, ErrorBody, StreamShutdown, api_error, market_preferences::MarketPreferences,
};
use axum::{
    Extension,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{Sink, SinkExt, StreamExt};
use std::{future::pending, sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::timeout,
};

mod heartbeat;
use heartbeat::{Activity, Incoming};

const MAX_CONNECTIONS: usize = 16;
const MAX_WRITE_BYTES: usize = 256 * 1024;
const MAX_EVENT_BYTES: usize = MAX_WRITE_BYTES - 256;
// Server frames are unmasked. RFC 6455 uses two header bytes and up to
// eight extra length bytes. Leave space for an automatic pong as well.
const FRAME_OVERHEAD: usize = 10;
const SEND_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(super) struct Connections(Arc<Semaphore>);

impl Connections {
    pub(super) fn new() -> Self {
        Self(Arc::new(Semaphore::new(MAX_CONNECTIONS)))
    }
}

#[utoipa::path(get, path = "/api/v1/stream/market", operation_id = "marketStream",
    description = "RFC 6455 upgrade for authorized F10a WAL replay. A session cookie requires the configured HTTPS origin or, when unset, an HTTP loopback Origin matching Host. See MarketStreamCommand and MarketStreamControl.",
    security(("adminSession" = []), ("adminBearer" = [])),
    responses((status = 101, description = "Market WebSocket opened"),
        (status = 400, body = ErrorBody), (status = 401, body = ErrorBody),
        (status = 403, body = ErrorBody), (status = 429, body = ErrorBody),
        (status = 503, body = ErrorBody, description = "Finance is unreachable")))]
pub(super) async fn upgrade(
    State(state): State<AppState>,
    Extension(preferences): Extension<Arc<MarketPreferences>>,
    Extension(connections): Extension<Connections>,
    shutdown: Option<Extension<StreamShutdown>>,
    headers: HeaderMap,
    websocket: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    if let Err(denied) = state.write_access.authorize_stream(&headers, true) {
        return denied.into_response();
    }
    let Ok(websocket) = websocket else {
        return api_error(
            StatusCode::BAD_REQUEST,
            "invalid_market_websocket_upgrade",
            "A valid WebSocket upgrade is required",
        );
    };
    let Some(permit) = connections.0.try_acquire_owned().ok() else {
        return api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "market_connection_limit",
            "Market connection limit reached",
        );
    };
    let reachable = state.finance.market_reachable().await;
    let Ok(session) = MarketStreamSession::open(state.write_access.clone(), &headers, preferences)
    else {
        return api_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "A valid administrator session is required",
        );
    };
    if !reachable {
        return api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "finance_unavailable",
            "Finance is unavailable",
        );
    }
    websocket
        .max_frame_size(MAX_COMMAND_BYTES)
        .max_message_size(MAX_COMMAND_BYTES)
        .read_buffer_size(MAX_COMMAND_BYTES)
        .write_buffer_size(MAX_EVENT_BYTES)
        .max_write_buffer_size(MAX_WRITE_BYTES)
        .on_upgrade(move |peer| serve(peer, session, state, shutdown.map(|s| s.0), permit))
}

async fn stopping(shutdown: &mut Option<StreamShutdown>) {
    if let Some(shutdown) = shutdown {
        let _ = shutdown.0.wait_for(|value| *value).await;
    } else {
        pending::<()>().await;
    }
}

#[derive(Debug, PartialEq, Eq)]
enum SendFailure {
    Interrupted,
    TooLarge,
}

fn encode(frame: MarketStreamFrame) -> Result<String, SendFailure> {
    let text = frame.to_text().map_err(|_| SendFailure::Interrupted)?;
    // Only a frame rejected before the first write allows a clean reset.
    if text.len() > MAX_EVENT_BYTES {
        return Err(SendFailure::TooLarge);
    }
    Ok(text)
}

async fn send<M: Into<Message>>(
    peer: &mut (impl Sink<Message> + Unpin),
    messages: impl IntoIterator<Item = M>,
    shutdown: &mut Option<StreamShutdown>,
) -> Result<(), SendFailure> {
    let write = async {
        for message in messages {
            peer.feed(message.into()).await?;
        }
        peer.flush().await
    };
    tokio::select! {
        biased;
        () = stopping(shutdown) => Err(SendFailure::Interrupted),
        result = timeout(SEND_TIMEOUT, write) => match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) | Err(_) => Err(SendFailure::Interrupted),
        }
    }
}

async fn send_control(
    peer: &mut (impl Sink<Message> + Unpin),
    control: MarketStreamControl,
    shutdown: &mut Option<StreamShutdown>,
) -> Result<(), SendFailure> {
    send(
        peer,
        [encode(MarketStreamFrame::Control(control))?],
        shutdown,
    )
    .await
}

async fn exchange(
    peer: &mut WebSocket,
    session: &mut MarketStreamSession,
    finance: &crate::finance::Finance,
    shutdown: &mut Option<StreamShutdown>,
) -> Result<(), SendFailure> {
    let (mut writer, reader) = peer.split();
    let mut incoming = Incoming::new(reader);
    loop {
        let Some(activity) = incoming
            .next(
                &mut writer,
                session.is_subscribed(),
                session.poll(finance),
                shutdown,
            )
            .await?
        else {
            return Ok(());
        };
        match activity {
            Activity::IdleCheck => {
                if let Err(code) = session.authorize() {
                    return send_control(
                        &mut writer,
                        MarketStreamControl::Error { code },
                        shutdown,
                    )
                    .await;
                }
            }
            Activity::Command(input) => {
                let control = match input {
                    Message::Text(text) => match session.command(text.as_str()) {
                        Ok(control) => control,
                        Err(code) => Some(MarketStreamControl::Error { code }),
                    },
                    Message::Binary(_) => Some(MarketStreamControl::Error {
                        code: MarketStreamError::InvalidSubscription,
                    }),
                    _ => return Ok(()),
                };
                if let Some(control) = control {
                    let revoked = control
                        == (MarketStreamControl::Error {
                            code: MarketStreamError::AuthorizationRevoked,
                        });
                    if revoked {
                        return send_control(&mut writer, control, shutdown).await;
                    }
                    incoming
                        .write_batch(
                            &mut writer,
                            [encode(MarketStreamFrame::Control(control))?],
                            shutdown,
                        )
                        .await?;
                }
            }
            Activity::Page(frames) => {
                // Flush a page together when it fits. Keep the original
                // message boundaries and never wait for the next page.
                let mut messages = Vec::with_capacity(frames.len());
                let mut bytes = 0;
                for frame in frames {
                    let message = encode(frame)?;
                    if bytes + message.len() > MAX_EVENT_BYTES {
                        incoming
                            .write_batch(&mut writer, messages.drain(..), shutdown)
                            .await?;
                        bytes = 0;
                    }
                    if let Err(code) = session.authorize() {
                        return send_control(
                            &mut writer,
                            MarketStreamControl::Error { code },
                            shutdown,
                        )
                        .await;
                    }
                    bytes += FRAME_OVERHEAD + message.len();
                    messages.push(message);
                }
                if !messages.is_empty() {
                    incoming
                        .write_batch(&mut writer, messages, shutdown)
                        .await?;
                }
            }
        }
    }
}

async fn serve(
    mut peer: WebSocket,
    mut session: MarketStreamSession,
    state: AppState,
    mut shutdown: Option<StreamShutdown>,
    _permit: OwnedSemaphorePermit,
) {
    let result = exchange(&mut peer, &mut session, &state.finance, &mut shutdown).await;
    let can_send_reset = match result {
        // Never write to an interrupted sink. A reset or close could flush
        // an incomplete data frame after shutdown or revocation.
        Err(SendFailure::Interrupted) => return,
        Err(SendFailure::TooLarge) => session.authorize().is_ok(),
        Ok(()) => false,
    };
    drop(session);
    if can_send_reset {
        let reset = MarketStreamControl::Reset {
            reason: ResetReason::ConsumerLagged,
        };
        if send_control(&mut peer, reset, &mut shutdown).await.is_err() {
            return;
        }
    }
    let _ = timeout(SEND_TIMEOUT, peer.send(Message::Close(None))).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn websocket_timeout_leaves_no_writable_sink_for_reset_or_close() {
        let peer = futures_util::sink::unfold((), |(), _: Message| pending::<Result<(), ()>>());
        tokio::pin!(peer);
        let frame = MarketStreamFrame::Control(MarketStreamControl::Unsubscribed);
        let outcome = send(&mut peer, [encode(frame).unwrap()], &mut None).await;
        assert_eq!(outcome, Err(SendFailure::Interrupted));
    }
}
