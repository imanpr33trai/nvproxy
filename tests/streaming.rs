//! Integration tests for streaming chat completions.

mod common;

use common::{spawn_mock_provider, spawn_proxy, test_state};
use futures::StreamExt;

#[tokio::test]
async fn streaming_response_is_forwarded_incrementally() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .contains("text/event-stream")
    );

    // Read the stream and collect all SSE data.
    let mut stream = resp.bytes_stream();
    let mut collected = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.unwrap();
        collected.push(String::from_utf8_lossy(&chunk).to_string());
    }
    let full = collected.concat();

    // Verify SSE framing and content.
    assert!(full.contains("data:"));
    assert!(full.contains("Hello"));
    assert!(full.contains("world"));
    assert!(full.contains("[DONE]"));
    assert!(full.contains("total_tokens"));
}

#[tokio::test]
async fn streaming_preserves_event_order() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
        }))
        .send()
        .await
        .unwrap();

    let mut stream = resp.bytes_stream();
    let mut full = String::new();
    while let Some(chunk) = stream.next().await {
        full.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
    }

    // "Hello" must appear before "world".
    let hello_pos = full.find("Hello").expect("Hello present");
    let world_pos = full.find("world").expect("world present");
    assert!(hello_pos < world_pos, "events out of order");
}

#[tokio::test]
async fn incomplete_stream_is_handled() {
    // Mock interrupts the stream without [DONE].
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        interrupt_stream: true,
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);

    // Consume the stream; it should terminate without hanging.
    let mut stream = resp.bytes_stream();
    let mut full = String::new();
    while let Some(chunk) = stream.next().await {
        full.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
    }
    // We still got the partial content.
    assert!(full.contains("Hello"));
    // No [DONE] since the stream was interrupted.
    assert!(!full.contains("[DONE]"));
}

#[tokio::test]
async fn streaming_request_is_counted_in_metrics() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let metrics = state.metrics.clone();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
        }))
        .send()
        .await
        .unwrap();

    // Drain the stream.
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let _ = chunk.unwrap();
    }

    // Give the server a moment to update metrics.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let snap = metrics.snapshot();
    assert!(snap.streaming_requests >= 1);
}

#[tokio::test]
async fn completed_stream_counts_as_successful() {
    let mock = spawn_mock_provider(common::MockConfig {
        stream: true,
        ..Default::default()
    })
    .await;
    let state = test_state(&mock.base_url);
    let metrics = state.metrics.clone();
    let (base, _handle) = spawn_proxy(state).await;

    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "nvidia/mock-model",
            "messages": [{"role": "user", "content": "hi"}],
            "stream": true,
        }))
        .send()
        .await
        .unwrap();

    // Drain the stream completely.
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let _ = chunk.unwrap();
    }

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let snap = metrics.snapshot();
    // A fully-consumed stream must be recorded as successful, not cancelled.
    assert_eq!(snap.successful_requests, 1, "snapshot: {snap:?}");
    assert_eq!(snap.cancelled_requests, 0, "snapshot: {snap:?}");
    assert_eq!(snap.total_requests, 1);
}
