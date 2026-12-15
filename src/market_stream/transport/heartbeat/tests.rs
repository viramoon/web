use super::*;
use futures_util::{sink, stream};
use std::{cell::Cell, future::pending};
use tokio::{
    sync::mpsc,
    time::{advance, sleep},
};

#[tokio::test(start_paused = true)]
async fn only_the_current_pong_before_the_deadline_counts() {
    let mut heartbeat = Heartbeat::new();
    let first_due = heartbeat.due;
    heartbeat.pong(b"unsolicited");
    assert_eq!(heartbeat.due, first_due);
    sleep_until(first_due).await;
    let Some(Message::Ping(first)) = heartbeat.ping() else {
        panic!("expected a Ping");
    };
    let deadline = heartbeat.due;
    heartbeat.pong(b"wrong");
    assert_eq!(heartbeat.due, deadline);
    advance(PONG_TIMEOUT - Duration::from_secs(1)).await;
    heartbeat.pong(&first);
    assert_eq!(heartbeat.due, Instant::now() + PING_INTERVAL);
    sleep_until(heartbeat.due).await;
    let Some(Message::Ping(second)) = heartbeat.ping() else {
        panic!("expected a second Ping");
    };
    assert_ne!(first, second);
    let deadline = heartbeat.due;
    heartbeat.pong(&first);
    assert_eq!(heartbeat.due, deadline);
    sleep_until(deadline).await;
    heartbeat.pong(&second);
    assert!(heartbeat.ping().is_none());
}

#[tokio::test(start_paused = true)]
async fn missing_replies_expire_idle_and_subscribed_sockets_even_during_a_stalled_read() {
    for subscribed in [false, true] {
        let mut incoming = Incoming::new(stream::pending::<Result<Message, ()>>());
        let start = Instant::now();
        let count = Cell::new(0);
        let mut auth_checks = 0;
        loop {
            let page = async {
                count.set(count.get() + 1);
                pending().await
            };
            match incoming
                .next(&mut sink::drain(), subscribed, page, &mut None)
                .await
                .unwrap()
            {
                Some(Activity::IdleCheck) if !subscribed => auth_checks += 1,
                None => break,
                _ => panic!("unexpected activity"),
            }
        }
        assert_eq!(count.get(), usize::from(subscribed));
        assert_eq!(auth_checks > 0, !subscribed);
        assert_eq!(start.elapsed(), PING_INTERVAL + PONG_TIMEOUT);
    }
}

fn channel() -> (
    mpsc::UnboundedSender<Message>,
    Incoming<impl Stream<Item = Result<Message, ()>> + Unpin>,
) {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let reader = stream::poll_fn(move |cx| receiver.poll_recv(cx).map(|input| input.map(Ok)));
    (sender, Incoming::new(reader))
}

// Each batch meets the normal write deadline. The page as a whole takes
// more than one complete probe cycle. Queue commands before the first reply.
async fn slow_page(commands: usize) {
    let (sender, mut incoming) = channel();
    let probes = Cell::new(0);
    let delivered = Cell::new(0);
    let writer = sink::unfold((), |(), message| async {
        match message {
            Message::Ping(bytes) => {
                if probes.get() == 0 {
                    for n in 0..commands {
                        sender.send(Message::Text(n.to_string().into())).unwrap();
                    }
                }
                probes.set(probes.get() + 1);
                sender.send(Message::Pong(bytes)).unwrap();
            }
            Message::Text(text) => {
                assert_eq!(text.as_str(), delivered.get().to_string());
                sleep(Duration::from_millis(800)).await;
                delivered.set(delivered.get() + 1);
            }
            _ => panic!("unexpected outbound frame"),
        }
        Ok::<_, ()>(())
    });
    tokio::pin!(writer);
    advance(PING_INTERVAL).await;
    for n in 0..65 {
        incoming
            .write_batch(&mut writer, [n.to_string()], &mut None)
            .await
            .unwrap();
        assert!(incoming.deferred.len() <= MAX_DEFERRED);
    }
    assert_eq!(delivered.get(), 65);
    if commands < MAX_DEFERRED {
        assert!(probes.get() >= 4);
    } else {
        assert!(incoming.heartbeat.verify_before_read);
    }
    let before = probes.get();
    let mut handled = 0;
    loop {
        let page = async {
            assert_eq!(handled, commands);
            if commands >= MAX_DEFERRED {
                assert!(probes.get() > before);
            }
            vec![]
        };
        match incoming
            .next(&mut writer, true, page, &mut None)
            .await
            .unwrap()
            .unwrap()
        {
            Activity::Command(Message::Text(command)) => {
                assert_eq!(command.as_str(), handled.to_string());
                handled += 1;
            }
            Activity::IdleCheck => {}
            Activity::Page(_) => break,
            _ => panic!("unexpected command"),
        }
    }
    assert_eq!(handled, commands);
    assert!(!incoming.heartbeat.verify_before_read);
}

#[tokio::test(start_paused = true)]
async fn slow_page_reads_pongs_and_preserves_command_order_even_when_the_queue_fills() {
    for commands in [0, 1, MAX_DEFERRED, MAX_DEFERRED + 5] {
        slow_page(commands).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_sequence_of_successful_writes_cannot_hide_a_missing_reply() {
    let mut incoming = Incoming::new(stream::pending::<Result<Message, ()>>());
    let writer = sink::unfold((), |(), message| async move {
        if matches!(message, Message::Text(_)) {
            sleep(Duration::from_millis(800)).await;
        }
        Ok::<_, ()>(())
    });
    tokio::pin!(writer);
    advance(PING_INTERVAL).await;
    let start = Instant::now();
    for _ in 0..65 {
        if let Err(error) = incoming
            .write_batch(&mut writer, ["record".into()], &mut None)
            .await
        {
            assert_eq!(error, SendFailure::Interrupted);
            assert_eq!(start.elapsed(), PONG_TIMEOUT);
            return;
        }
    }
    panic!("peer did not acknowledge a single probe");
}

#[tokio::test(start_paused = true)]
async fn shutdown_cancels_a_probe_write_without_retrying_the_sink() {
    let mut incoming = Incoming::new(stream::pending::<Result<Message, ()>>());
    let (signal, receiver) = tokio::sync::watch::channel(false);
    let writer = sink::unfold((), |(), message| {
        assert!(matches!(message, Message::Ping(_)));
        signal.send_replace(true);
        pending::<Result<(), ()>>()
    });
    tokio::pin!(writer);
    let start = Instant::now();
    let result = incoming
        .next(
            &mut writer,
            true,
            pending(),
            &mut Some(StreamShutdown(receiver)),
        )
        .await;
    assert!(matches!(result, Err(SendFailure::Interrupted)));
    assert_eq!(start.elapsed(), PING_INTERVAL);
}

#[tokio::test(start_paused = true)]
async fn a_saturated_queue_requires_a_fresh_reply_before_starting_more_work() {
    let (sender, mut incoming) = channel();
    let probes = Cell::new(0);
    let writer = sink::unfold((), |(), message| async {
        if let Message::Ping(bytes) = message {
            probes.set(probes.get() + 1);
            if probes.get() == 1 {
                for n in 0..=MAX_DEFERRED {
                    sender.send(Message::Text(n.to_string().into())).unwrap();
                }
                sender.send(Message::Pong(bytes)).unwrap();
            }
        } else {
            sleep(Duration::from_millis(10)).await;
        }
        Ok::<_, ()>(())
    });
    tokio::pin!(writer);
    advance(PING_INTERVAL).await;
    incoming
        .write_batch(&mut writer, ["page".into()], &mut None)
        .await
        .unwrap();
    assert_eq!(incoming.deferred.len(), MAX_DEFERRED);
    let mut replies = 0;
    loop {
        let no_read = async { panic!("the delayed Pong must not resume the WAL") };
        match incoming
            .next(&mut writer, true, no_read, &mut None)
            .await
            .unwrap()
        {
            Some(Activity::Command(Message::Text(command))) => {
                assert_eq!(command.as_str(), replies.to_string());
                replies += 1;
                incoming
                    .write_batch(&mut writer, ["ack".into()], &mut None)
                    .await
                    .unwrap();
            }
            Some(Activity::IdleCheck) => {}
            None => break,
            _ => panic!("unexpected activity"),
        }
    }
    assert_eq!(replies, MAX_DEFERRED + 1);
    assert_eq!(probes.get(), 2);
}
