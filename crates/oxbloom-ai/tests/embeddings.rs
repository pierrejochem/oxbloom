//! The embedding types and the registry `AiEmbeddings`.

use std::sync::Arc;

use async_trait::async_trait;
use oxbloom_ai::{
    AiEmbeddings, AiError, DEFAULT_PROVIDER, EmbeddingModel, EmbeddingRequest, EmbeddingResponse,
    NamedEmbeddingModel, Usage,
};

/// Answers each request with the given number of vectors.
struct Vectors(usize);

#[async_trait]
impl EmbeddingModel for Vectors {
    async fn embed(&self, _: EmbeddingRequest) -> Result<EmbeddingResponse, AiError> {
        Ok(EmbeddingResponse::new(
            vec![vec![0.125]; self.0],
            Usage::default(),
            "m",
        ))
    }
}

fn named(name: &str, vectors: usize) -> NamedEmbeddingModel {
    NamedEmbeddingModel::new(name, Arc::new(Vectors(vectors)))
}

#[test]
fn registry_finds_models_by_name() {
    let models = AiEmbeddings::new(vec![named("b", 1), named(DEFAULT_PROVIDER, 1)]).unwrap();
    assert_eq!(models.names().collect::<Vec<_>>(), ["b", "default"]);
    assert!(models.get("b").is_some());
    assert!(models.get("c").is_none());
    assert!(models.default_model().is_some());
    assert_eq!(
        format!("{models:?}"),
        r#"AiEmbeddings { names: ["b", "default"] }"#
    );
}

#[test]
fn two_models_of_one_name_are_an_error() {
    let error = AiEmbeddings::new(vec![named("a", 1), named("a", 1)]).unwrap_err();
    assert_eq!(error.name, "a");
    assert_eq!(
        error.to_string(),
        "two AI embedding providers have the name `a`"
    );
}

#[tokio::test]
async fn embed_text_returns_the_one_vector() {
    assert_eq!(Vectors(1).embed_text("x").await, Ok(vec![0.125]));
    assert_eq!(Vectors(0).embed_text("x").await, Err(AiError::Decode));
    assert_eq!(Vectors(2).embed_text("x").await, Err(AiError::Decode));
}

#[test]
fn debug_shows_counts_only() {
    let request = EmbeddingRequest::new(["s3cret-input", "other"])
        .model("m\n")
        .dimensions(3);
    let shown = format!("{request:?}");
    assert!(!shown.contains("s3cret"), "{shown}");
    assert!(shown.contains("inputs: 2"), "{shown}");
    assert!(shown.contains(r#"model: Some("m")"#), "{shown}");

    let response = EmbeddingResponse::new(vec![vec![0.625, 0.5]], Usage::new(7, 0), "m");
    let shown = format!("{response:?}");
    assert!(!shown.contains("0.625"), "{shown}");
    assert!(shown.contains("vectors: 1"), "{shown}");
}
