//! In a binary of its own, because it drops every reader connection on the server.

mod common;

use std::collections::HashMap;
use std::time::Duration;

use redisevents::Connection;
use redisevents::wire::Keys;
use scenarify::eventually::eventually;
use scenarify::{Error, block_on};
use scenarify_redis::{PublishOptions, StreamRecorder, StreamSender, redis};
use uuid::Uuid;

#[test]
fn the_recorder_misses_and_repeats_nothing_when_its_connection_drops() {
    let Some(address) = common::address() else { return };
    block_on(async {
        let connection = Connection::connect(&format!("redis://{address}")).await.unwrap();
        let topic = format!("drops-{}", Uuid::new_v4());
        let (topics, partitions) = ([topic.clone()], HashMap::from([(topic.clone(), 2)]));
        let sender = StreamSender::start(&connection, &topics, &partitions).await.unwrap();
        let recorder = StreamRecorder::start(&connection, &topics, &partitions).await.unwrap();
        let mut sent = Vec::new();
        let mut killed = 0;
        for round in 0..60 {
            if round % 20 == 10 {
                killed += kill_readers(&connection).await;
            }
            let id = Uuid::new_v4().to_string();
            sender.publish(&topic, "Sent", Some(&id), "{}", &PublishOptions::new()).await.unwrap();
            sent.push(id);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(killed > 0, "no reader connection was found to drop");
        let received = || recorder.messages(&topic, None).unwrap().iter().map(|m| m.key.clone()).collect::<Vec<_>>();
        eventually(Duration::from_secs(10), "every message recorded", || async {
            if received().len() >= sent.len() { Ok(()) } else { Err(Error::new("still missing some")) }
        })
        .await
        .unwrap();
        let mut received = received();
        received.sort();
        sent.sort();
        assert_eq!(received, sent);
        recorder.stop().await;
    });
}

async fn kill_readers(connection: &Connection) -> u32 {
    let clients: String = redis::cmd("CLIENT").arg("LIST").query_async(&mut connection.shared()).await.unwrap();
    let mut killed = 0;
    for client in clients.lines().filter(|line| line.contains("name=streams-rd:")) {
        let id = client.split(' ').find_map(|part| part.strip_prefix("id=")).unwrap();
        killed += redis::cmd("CLIENT").arg("KILL").arg("ID").arg(id).query_async::<u32>(&mut connection.shared()).await.unwrap();
    }
    killed
}

#[test]
fn the_recorder_misses_nothing_when_an_error_makes_it_start_over() {
    let Some(address) = common::address() else { return };
    block_on(async {
        let connection = Connection::connect(&format!("redis://{address}")).await.unwrap();
        let topic = format!("restart-{}", Uuid::new_v4());
        let topics = [topic.clone()];
        let sender = StreamSender::start(&connection, &topics, &HashMap::new()).await.unwrap();
        let recorder = StreamRecorder::start(&connection, &topics, &HashMap::new()).await.unwrap();
        let publish = async |n: u32| {
            sender.publish(&topic, "Sent", Some(&n.to_string()), "{}", &PublishOptions::new()).await.unwrap();
        };
        publish(0).await;
        recorder.wait_for(&topic, None, Duration::from_secs(5), "the first", |_| Ok(true)).await.unwrap();

        // A key of the wrong type in the stream's place is an error that the reader does not retry.
        let stream = Keys::from_env().stream(&topic, 0, true);
        let aside = format!("{stream}:aside");
        let mut redis = connection.shared();
        redis::cmd("RENAME").arg(&stream).arg(&aside).exec_async(&mut redis).await.unwrap();
        redis::cmd("SET").arg(&stream).arg("not a stream").exec_async(&mut redis).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        redis::cmd("RENAME").arg(&aside).arg(&stream).exec_async(&mut redis).await.unwrap();
        for n in 1..=5 {
            publish(n).await;
        }
        recorder.wait_for(&topic, None, Duration::from_secs(10), "the last", |m| Ok(m.key == "5")).await.unwrap();
        let keys: Vec<_> = recorder.messages(&topic, None).unwrap().iter().map(|m| m.key.clone()).collect();
        assert_eq!(keys, ["0", "1", "2", "3", "4", "5"]);
        recorder.stop().await;
    });
}
