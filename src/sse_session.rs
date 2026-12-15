//! Keep SSE sources pull-driven, but make their lifetime independent of HTTP backpressure.
use crate::{StreamShutdown, auth::WriteAccess};
use axum::http::HeaderMap;
use futures_util::{Stream, StreamExt, stream::BoxStream};
use std::{
    convert::Infallible,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
    time::Duration,
};
use tokio::{
    task::JoinHandle,
    time::{Instant, MissedTickBehavior},
};

const AUTH_INTERVAL: Duration = Duration::from_secs(1);
// Both feeds have a 15 s heartbeat. A client making no progress for three
// intervals must reconnect, even if its bearer credential is still valid.
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(45);

pub(crate) async fn wait_for_shutdown(shutdown: &mut Option<StreamShutdown>) {
    match shutdown {
        Some(StreamShutdown(receiver)) => {
            let _ = receiver.wait_for(|stopping| *stopping).await;
        }
        None => std::future::pending().await,
    }
}

struct Live<T> {
    // Own the reader, its partially decoded bytes, subscription and permit together.
    source: BoxStream<'static, T>,
    policy: WriteAccess,
    headers: HeaderMap,
    shutdown: Option<StreamShutdown>,
    last_delivery: Instant,
}

struct State<T> {
    live: Option<Live<T>>,
    waiting: Option<Waker>,
    revoked: bool,
}

impl<T> State<T> {
    fn check(&mut self) -> bool {
        let Some(live) = &self.live else {
            return false;
        };
        let stopping = live
            .shutdown
            .as_ref()
            .is_some_and(|stop| stop.0.has_changed().is_err() || *stop.0.borrow());
        if !stopping {
            if live.policy.authorize_stream(&live.headers, false).is_err() {
                self.revoked = true;
            } else if live.last_delivery.elapsed() < IDLE_TIMEOUT {
                return true;
            }
        }
        self.live = None;
        false
    }
}

struct Body<T> {
    state: Arc<Mutex<State<T>>>,
    monitor: JoinHandle<()>,
    on_revoked: Option<fn() -> T>,
}

impl<T> Drop for Body<T> {
    fn drop(&mut self) {
        // Dropping an HTTP body must release the permit synchronously, even
        // when the monitor has just upgraded its weak reference.
        self.monitor.abort();
        self.state.lock().unwrap_or_else(|e| e.into_inner()).live = None;
    }
}

impl<T> Stream for Body<T> {
    type Item = Result<T, Infallible>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.waiting = None;
        // The lock covers one synchronous poll only. No frame is prefetched.
        // Recheck after decoding, immediately before yielding to the HTTP stack.
        let next = state
            .live
            .as_mut()
            .map(|live| live.source.as_mut().poll_next(cx));
        match next {
            Some(Poll::Pending) if state.check() => {
                state.waiting = Some(cx.waker().clone());
                Poll::Pending
            }
            Some(Poll::Ready(Some(frame))) if state.check() => {
                state.live.as_mut().unwrap().last_delivery = Instant::now();
                Poll::Ready(Some(Ok(frame)))
            }
            _ => {
                state.live = None;
                let revoked = std::mem::take(&mut state.revoked);
                Poll::Ready(if revoked {
                    self.on_revoked.map(|event| Ok(event()))
                } else {
                    None
                })
            }
        }
    }
}

pub(crate) fn supervise<T: Send + 'static>(
    source: impl Stream<Item = T> + Send + 'static,
    policy: WriteAccess,
    headers: HeaderMap,
    mut shutdown: Option<StreamShutdown>,
    on_revoked: Option<fn() -> T>,
) -> impl Stream<Item = Result<T, Infallible>> + Send + 'static {
    let now = Instant::now();
    let state = Arc::new(Mutex::new(State {
        live: Some(Live {
            source: source.boxed(),
            policy,
            headers,
            shutdown: shutdown.clone(),
            last_delivery: now,
        }),
        waiting: None,
        revoked: false,
    }));
    let weak = Arc::downgrade(&state);
    let monitor = tokio::spawn(async move {
        let mut tick = tokio::time::interval_at(now + AUTH_INTERVAL, AUTH_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = wait_for_shutdown(&mut shutdown) => {},
                _ = tick.tick() => {},
            }
            let Some(state) = weak.upgrade() else { return };
            let waiting = {
                let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
                if state.check() {
                    continue;
                }
                state.waiting.take()
            };
            if let Some(waker) = waiting {
                waker.wake();
            }
            return;
        }
    });
    Body {
        state,
        monitor,
        on_revoked,
    }
}
