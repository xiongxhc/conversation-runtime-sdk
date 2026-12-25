//! Whole calls against scripted recognition, agent and speech servers.

mod support;

use std::time::Duration;

use serde_json::json;
use support::{Browser, Upstream, World};

#[tokio::test]
async fn a_call_of_two_turns_keeps_the_agent_conversation() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;

    let first = browser.ask("what time is it").await;
    assert_eq!(first.transcript, "what time is it");
    assert_eq!(first.answer, "You said what time is it.");
    assert_eq!(first.outcome, "completed");
    assert!(first.audio_bytes > 0);
    let second = browser.ask("and tomorrow").await;
    assert_eq!(second.answer, "You said and tomorrow.");
    assert_eq!(second.turn, first.turn + 1);

    let requests = world.upstream.agent_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].authorization, "Bearer token-ana");
    assert_eq!(requests[0].language.as_deref(), Some("en"));
    assert_eq!(
        requests[0].body,
        json!({ "agentId": 7, "conversationId": "", "query": "what time is it" })
    );
    assert_eq!(requests[1].body["conversationId"], "conversation-token-ana");

    browser.send(json!({ "type": "end" })).await;
    assert_eq!(browser.ended().await, "hangup");
    assert!(world.upstream.aborts().is_empty());
}

#[tokio::test]
async fn speaking_over_an_answer_stops_the_sound_the_speech_and_the_agent() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    browser.play = false;

    world.upstream.hear("tell me a long story");
    browser.speak().await;
    let audio = browser.next_audio().await;

    world.upstream.hear("stop");
    browser.speak().await;
    let flush = browser.until("flush").await;
    assert_eq!(flush["generation"], audio.generation);
    let end = browser.until("answer_end").await;
    assert_eq!(end["outcome"], "interrupted");
    let interrupted = end["turn"].clone();

    browser.play = true;
    let next = browser.answer().await;
    assert_eq!(next.answer, "You said stop.");
    assert!(next.turn > interrupted.as_u64().unwrap());
    assert!(
        next.generations
            .iter()
            .all(|generation| *generation > audio.generation),
        "sound of the interrupted answer was sent after the flush"
    );
    assert_eq!(world.upstream.aborts(), ["conversation-token-ana"]);
}

#[tokio::test]
async fn speaking_over_the_end_of_a_finished_answer_stops_the_sound() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    browser.play = false;

    world.upstream.hear("hello");
    browser.speak().await;
    let audio = browser.next_audio().await;
    assert_eq!(browser.until("answer_end").await["outcome"], "completed");

    world.upstream.hear("another question");
    browser.speak().await;
    assert_eq!(browser.until("flush").await["generation"], audio.generation);
    browser.play = true;
    assert_eq!(browser.answer().await.answer, "You said another question.");
}

#[tokio::test]
async fn two_calls_share_nothing_and_a_second_call_for_one_person_is_refused() {
    let world = World::start().await;
    let mut ana = world.call("ana").await;
    let mut ben = world.call("ben").await;

    let refused = world.ticket("ana").await;
    let mut refused = world.connect(&refused).await;
    assert_eq!(refused.ended().await, "busy");

    // The scripted recogniser answers in order, so the turns are taken one after the other.
    assert_eq!(ana.ask("one").await.answer, "You said one.");
    assert_eq!(ben.ask("two").await.answer, "You said two.");
    let requests = world.upstream.agent_requests();
    assert_eq!(requests[0].authorization, "Bearer token-ana");
    assert_eq!(requests[1].authorization, "Bearer token-ben");
    assert_eq!(requests[1].body["conversationId"], "");

    ana.send(json!({ "type": "end" })).await;
    assert_eq!(ana.ended().await, "hangup");
    ana.closed().await;
    let mut again = world.call("ana").await;
    assert_eq!(again.ask("three").await.answer, "You said three.");
}

#[tokio::test]
async fn hanging_up_during_an_answer_aborts_the_agent_and_frees_the_slot() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    world.upstream.hear("tell me a long story");
    browser.speak().await;
    browser.until("answer").await;
    drop(browser);

    world.upstream.wait_for_abort().await;
    let mut browser = world.call_again("ana", Duration::from_secs(5)).await;
    assert_eq!(browser.ask("hello").await.answer, "You said hello.");
}

#[tokio::test]
async fn a_failed_recognition_and_a_broken_agent_stream_cost_one_turn_each() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;

    world.upstream.fail_recognition();
    browser.speak().await;
    assert_eq!(browser.until("problem").await["code"], "recognition");

    world.upstream.hear("cut the stream");
    browser.speak().await;
    assert_eq!(browser.until("answer_end").await["outcome"], "failed");
    assert_eq!(browser.until("problem").await["code"], "agent");

    world.upstream.hear("report an error");
    browser.speak().await;
    assert_eq!(browser.until("answer_end").await["outcome"], "failed");
    let problem = browser.until("problem").await;
    assert_eq!(problem, json!({ "type": "problem", "code": "agent" }));

    assert_eq!(browser.ask("hello").await.answer, "You said hello.");
}

#[tokio::test]
async fn each_sentence_is_its_own_speech_request() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    let answer = browser.ask("answer in two sentences").await;
    assert_eq!(answer.outcome, "completed");
    assert_eq!(
        world.upstream.spoken(),
        [
            "The first sentence is long enough.",
            "The second one follows it."
        ]
    );
}

#[tokio::test]
async fn a_sentence_that_takes_long_to_make_is_still_spoken() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    let answer = browser.ask("this slowly").await;
    assert_eq!(answer.outcome, "completed");
    assert!(answer.audio_bytes > 0);
}

#[tokio::test]
async fn a_confirmation_request_reaches_the_page_and_is_announced() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    world.upstream.hear("book it");
    browser.speak().await;
    let event = browser.until("agent_event").await;
    assert_eq!(event["event"]["proposal_id"], "p-1");
    let answer = browser.answer().await;
    assert_eq!(answer.answer, "Please check the screen.");
    assert_eq!(answer.outcome, "completed");
}

#[tokio::test]
async fn muting_mid_sentence_answers_it_and_later_sound_is_ignored() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    world.upstream.hear("hello");
    browser.sound(6, Browser::SPEECH).await;
    browser.until("state").await;
    browser.send(json!({ "type": "mute", "muted": true })).await;
    assert_eq!(browser.answer().await.answer, "You said hello.");
    browser.speak().await;
    browser
        .send(json!({ "type": "mute", "muted": false }))
        .await;
    // Nothing was recognised while muted: the next scripted words belong to the next sentence.
    assert_eq!(browser.ask("again").await.answer, "You said again.");
}

#[tokio::test]
async fn messages_that_break_the_protocol_end_the_call() {
    for message in [
        "not json".to_owned(),
        json!({ "type": "unknown" }).to_string(),
        json!({ "type": "played", "sequence": 99 }).to_string(),
        json!({ "type": "start", "version": 1, "ticket": "again" }).to_string(),
        json!({ "type": "end", "extra": 1 }).to_string(),
    ] {
        let world = World::start().await;
        let mut browser = world.call("ana").await;
        browser.send_text(message).await;
        assert_eq!(browser.ended().await, "protocol");
    }
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    browser.flood().await;
    assert_eq!(browser.ended().await, "protocol");
}

#[tokio::test]
async fn a_ticket_works_once_and_only_for_the_right_page_and_version() {
    let world = World::start().await;
    let ticket = world.ticket("ana").await;
    assert_eq!(
        world.connect_from(&ticket, "https://evil.example").await,
        403
    );

    let mut browser = world.connect_raw().await;
    browser
        .send(json!({ "type": "start", "version": 2, "ticket": ticket }))
        .await;
    assert_eq!(browser.ended().await, "version");

    let mut first = world.connect(&ticket).await;
    assert_eq!(first.next().await["type"], "ready");
    let mut second = world.connect(&ticket).await;
    assert_eq!(second.ended().await, "ticket");
}

#[tokio::test]
async fn only_the_product_backend_can_create_a_call() {
    let world = World::start().await;
    let call = |agent: serde_json::Value| json!({ "subject": "ana", "agent": agent });
    let valid = call(json!({ "bearer_token": "secret-token" }));
    assert_eq!(world.create(Some("wrong"), &valid).await.0, 401);
    assert_eq!(world.create(None, &valid).await.0, 401);
    assert_eq!(world.create_authorized(&valid).await.0, 201);

    for (request, code) in [
        (json!({ "subject": "ana" }), "invalid_request"),
        (
            json!({ "subject": "", "agent": { "bearer_token": "t" } }),
            "invalid_subject",
        ),
        (
            call(json!({ "bearer_token": "secret-token", "url": "https://x" })),
            "invalid_request",
        ),
        (call(json!({ "bearer_token": "" })), "invalid_bearer_token"),
        (
            call(json!({ "bearer_token": "t", "conversation_id": ".." })),
            "invalid_conversation_id",
        ),
        (
            call(json!({ "bearer_token": "secret-token\n" })),
            "invalid_bearer_token",
        ),
        (
            call(json!({ "bearer_token": "t", "body": { "query": "x" } })),
            "reserved_body_field",
        ),
        (
            call(json!({ "bearer_token": "t", "headers": { "X-Other": "x" } })),
            "header_not_allowed",
        ),
    ] {
        let (status, body) = world.create_authorized(&request).await;
        assert_eq!(
            (status, body.as_str()),
            (400, format!("{{\"error\":\"{code}\"}}").as_str())
        );
        assert!(!body.contains("secret"));
    }
}

#[tokio::test]
async fn stopping_the_server_ends_calls_in_order() {
    let mut world = World::start().await;
    let mut browser = world.call("ana").await;
    world.upstream.hear("tell me a long story");
    browser.speak().await;
    browser.until("answer").await;
    world.stop();
    assert_eq!(browser.ended().await, "server_stopping");
    world.stopped().await;
    assert_eq!(world.upstream.aborts().len(), 1);
}

#[tokio::test]
async fn an_unused_call_is_ended_when_idle() {
    let world = World::start_with("idle_seconds = 10", Upstream::start().await).await;
    let mut browser = world.call("ana").await;
    assert_eq!(browser.ended().await, "idle");
}

#[tokio::test]
async fn interrupting_an_agent_that_is_working_silently_aborts_it_at_once() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    browser.ask("hello").await;
    world.upstream.hear("think silently");
    browser.speak().await;
    while browser.until("state").await["state"] != "thinking" {}
    tokio::time::sleep(Duration::from_millis(300)).await;

    let interrupted = std::time::Instant::now();
    assert_eq!(browser.ask("stop").await.outcome, "interrupted");
    assert_eq!(browser.answer().await.answer, "You said stop.");
    assert!(interrupted.elapsed() < Duration::from_millis(3_500));
    assert_eq!(world.upstream.aborts(), ["conversation-token-ana"]);
}

#[tokio::test]
async fn an_agent_that_never_names_its_conversation_cannot_keep_the_slot() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    world.upstream.hear("stay unnamed");
    browser.speak().await;
    browser.until("answer").await;
    drop(browser);
    world.call_again("ana", Duration::from_secs(8)).await;
}

#[tokio::test]
async fn a_browser_that_plays_nothing_is_reported_and_then_idle() {
    let world = World::start_with("idle_seconds = 10", Upstream::start().await).await;
    let mut browser = world.call("ana").await;
    browser.play = false;
    world.upstream.hear("hello");
    browser.speak().await;
    assert_eq!(browser.until("answer_end").await["outcome"], "completed");
    assert_eq!(browser.until("problem").await["code"], "playback");
    assert_eq!(browser.ended().await, "idle");
}

#[tokio::test]
async fn words_before_the_microphone_went_quiet_are_answered() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    world.upstream.hear("hello");
    browser.sound(6, Browser::SPEECH).await;
    assert_eq!(browser.answer().await.answer, "You said hello.");
}

#[tokio::test]
async fn silent_strangers_cannot_keep_callers_out() {
    let world = World::start().await;
    let mut strangers = Vec::new();
    for _ in 0..64 {
        strangers.push(world.connect_raw().await);
    }
    let mut browser = world.call("ana").await;
    assert_eq!(browser.ask("hello").await.answer, "You said hello.");
    assert_eq!(strangers[0].ended().await, "busy");
}

#[tokio::test]
async fn an_agent_event_too_large_to_show_fails_the_turn_without_the_notice() {
    let world = World::start().await;
    let mut browser = world.call("ana").await;
    world.upstream.hear("send too much");
    browser.speak().await;
    assert_eq!(browser.until("answer_end").await["outcome"], "failed");
    assert_eq!(browser.until("problem").await["code"], "agent");
}
