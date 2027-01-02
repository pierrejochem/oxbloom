//! `MockEmbeddingModel`.

#![cfg(feature = "ai")]

use oxbloom_ai::{AiError, EmbeddingModel, EmbeddingRequest};
use oxbloom_test::MockEmbeddingModel;

#[tokio::test]
async fn the_mock_is_repeatable() {
    let mock = MockEmbeddingModel::new();
    let reply = mock
        .embed(EmbeddingRequest::new(["cat", "dog", "cat"]))
        .await
        .unwrap();
    assert_eq!(reply.vectors.len(), 3);
    assert!(reply.vectors.iter().all(|vector| vector.len() == 8));
    assert_eq!(reply.vectors[0], reply.vectors[2]);
    assert_ne!(reply.vectors[0], reply.vectors[1]);
    assert_eq!(mock.embed_text("cat").await.unwrap(), reply.vectors[0]);
    assert!(reply.vectors[0].iter().all(|x| x.abs() <= 1.0));
    assert_eq!(reply.model, "mock");
}

#[tokio::test]
async fn the_length_can_be_set() {
    let mock = MockEmbeddingModel::new().dimensions(3);
    assert_eq!(mock.embed_text("x").await.unwrap().len(), 3);
    let asked = EmbeddingRequest::new(["x"]).dimensions(5);
    assert_eq!(mock.embed(asked).await.unwrap().vectors[0].len(), 5);
}

#[tokio::test]
async fn records_requests_and_fails_once_as_scripted() {
    let mock = MockEmbeddingModel::new();
    let clone = mock.clone();
    mock.fail(AiError::Timeout);
    assert_eq!(clone.embed_text("a").await, Err(AiError::Timeout));
    assert!(clone.embed_text("b").await.is_ok());
    let inputs: Vec<_> = mock.requests().into_iter().map(|r| r.inputs).collect();
    assert_eq!(inputs, [["a"], ["b"]]);
    assert_eq!(
        format!("{mock:?}"),
        "MockEmbeddingModel { failures: 0, requests: 2 }"
    );
}

#[tokio::test]
async fn an_empty_text_is_refused_as_by_the_adapter() {
    let mock = MockEmbeddingModel::new();
    assert_eq!(mock.embed_text("").await, Err(AiError::InvalidRequest));
}
