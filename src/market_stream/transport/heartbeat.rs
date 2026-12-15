//! WebSocket liveness is independent of WAL activity.
use super::{
    AUTH_INTERVAL, MarketStreamFrame, Message, SendFailure, StreamShutdown, send, stopping,
};
use futures_util::{Sink, Stream, StreamExt};
use std::{collections::VecDeque, time::Duration};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval, sleep_until};
use uuid::Uuid;

const PING_INTERVAL: Duration = Duration::from_secs(15);
const PONG_TIMEOUT: Duration = Duration::from_secs(30);
// Each command is already bounded to MAX_COMMAND_BYTES at the socket.
const MAX_DEFERRED: usize = 8;

struct Heartbeat {
    due: Instant,
    outstanding: Option<Uuid>,
    // A locally blocked reader must verify the link before starting another page.
    verify_before_read: bool,
}

impl Heartbeat {
    fn new() -> Self {
        Self {
            due: Instant::now() + PING_INTERVAL,
            outstanding: None,
            verify_before_read: false,
        }
    }

    fn ping(&mut self) -> Option<Message> {
        if self.outstanding.is_some() {
            return None;
        }
        let id = Uuid::new_v4();
        self.outstanding = Some(id);
        self.due = Instant::now() + PONG_TIMEOUT;
        Some(Message::Ping(id.as_bytes().to_vec().into()))
    }

    fn pong(&mut self, payload: &[u8]) {
        let now = Instant::now();
        if now < self.due && self.outstanding.is_some_and(|id| payload == id.as_bytes()) {
            self.outstanding = None;
            self.due = now + PING_INTERVAL;
            self.verify_before_read = false;
        }
    }

    fn backpressure(&mut self) {
        // The peer's Pong may now be behind commands we cannot read yet.
        // Discard this probe and require a fresh reply after draining the queue.
        self.outstanding = None;
        self.due = Instant::now();
        self.verify_before_read = true;
    }
}

pub(super) enum Activity {
    IdleCheck,
    Command(Message),
    Page(Vec<MarketStreamFrame>),
}

pub(super) struct Incoming<R> {
    reader: R,
    heartbeat: Heartbeat,
    deferred: VecDeque<Message>,
    idle_auth: Interval,
}

impl<R, E> Incoming<R>
where
    R: Stream<Item = Result<Message, E>> + Unpin,
{
    pub(super) fn new(reader: R) -> Self {
        let mut idle_auth = interval(AUTH_INTERVAL);
        idle_auth.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Self {
            reader,
            heartbeat: Heartbeat::new(),
            deferred: VecDeque::new(),
            idle_auth,
        }
    }

    pub(super) async fn next(
        &mut self,
        writer: &mut (impl Sink<Message> + Unpin),
        subscribed: bool,
        page: impl Future<Output = Vec<MarketStreamFrame>>,
        shutdown: &mut Option<StreamShutdown>,
    ) -> Result<Option<Activity>, SendFailure> {
        if let Some(command) = self.deferred.pop_front() {
            return Ok(Some(Activity::Command(command)));
        }
        // Keep the same in-flight request across probes and both kinds of
        // control frame. Commands and shutdown can still cancel it.
        tokio::pin!(page);
        loop {
            if Instant::now() >= self.heartbeat.due {
                let Some(ping) = self.heartbeat.ping() else {
                    return Ok(None);
                };
                send(writer, [ping], shutdown).await?;
            }
            let reading = subscribed && !self.heartbeat.verify_before_read;
            tokio::select! {
                () = stopping(shutdown) => return Ok(None),
                () = sleep_until(self.heartbeat.due) => continue,
                _ = self.idle_auth.tick(), if !reading => return Ok(Some(Activity::IdleCheck)),
                input = self.reader.next() => match input {
                    // Tungstenite flushes its queued Pong on the next read.
                    Some(Ok(Message::Ping(_))) => {}
                    Some(Ok(Message::Pong(payload))) => self.heartbeat.pong(&payload),
                    Some(Ok(message)) => return Ok(Some(Activity::Command(message))),
                    _ => return Ok(None),
                },
                frames = &mut page, if reading => return Ok(Some(Activity::Page(frames))),
            }
        }
    }

    pub(super) async fn write_batch(
        &mut self,
        writer: &mut (impl Sink<Message> + Unpin),
        messages: impl IntoIterator<Item = String>,
        shutdown: &mut Option<StreamShutdown>,
    ) -> Result<(), SendFailure> {
        // A large page can take several heartbeat intervals, even though
        // each individual write is bounded. Only inject Pings between writes.
        // At capacity finish the accepted page and drain its commands.
        // During the fresh probe, next() owns the deadline and won't read
        // another page. Command acknowledgements cannot restart that probe.
        if self.heartbeat.verify_before_read {
            return send(writer, messages, shutdown).await;
        }
        if Instant::now() >= self.heartbeat.due {
            let ping = self.heartbeat.ping().ok_or(SendFailure::Interrupted)?;
            send(writer, [ping], shutdown).await?;
        }
        let write = send(writer, messages, shutdown);
        tokio::pin!(write);
        while self.heartbeat.outstanding.is_some() {
            tokio::select! {
                result = &mut write => return result,
                () = sleep_until(self.heartbeat.due) => return Err(SendFailure::Interrupted),
                input = self.reader.next() => match input {
                    Some(Ok(Message::Pong(payload))) => self.heartbeat.pong(&payload),
                    Some(Ok(Message::Ping(_))) => {}
                    Some(Ok(command @ (Message::Text(_) | Message::Binary(_)))) => {
                        // Finish this page and its checkpoint before handling
                        // commands, just as for a command still in the socket.
                        self.deferred.push_back(command);
                        if self.deferred.len() == MAX_DEFERRED {
                            self.heartbeat.backpressure();
                        }
                    }
                    _ => return Err(SendFailure::Interrupted),
                }
            }
        }
        write.await
    }
}

#[cfg(test)]
mod tests;
