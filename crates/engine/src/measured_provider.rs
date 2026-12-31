//! The embedding provider as the engine uses it: every call is measured as
//! `crystalline.embedding.duration`.

use std::sync::Arc;

use crystalline_core::metrics;
use crystalline_index::{DeviceReport, EmbeddingProvider, Result};
use futures::future::BoxFuture;
use tokio::time::Instant;

use crate::query_embed::QUERY_EMBED_TIMEOUT;

/// A provider that answers like the one inside and measures its calls. Every
/// method of the trait is passed on, also those with a default body: the
/// default would answer for this type and not for the provider inside.
pub(crate) struct MeasuredProvider {
    inner: Arc<dyn EmbeddingProvider>,
    /// The configured name.
    name: String,
}

impl MeasuredProvider {
    /// `inner`, configured as `name`, with its calls measured.
    pub(crate) fn around(
        inner: Arc<dyn EmbeddingProvider>,
        name: &str,
    ) -> Arc<dyn EmbeddingProvider> {
        Arc::new(Self {
            inner,
            name: name.to_string(),
        })
    }

    /// `answer` with its time taken from now on. While metrics are off it is
    /// handed back as it is.
    fn measured<'a>(
        &'a self,
        query: bool,
        answer: BoxFuture<'a, Result<Vec<Vec<f32>>>>,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>>> {
        if !metrics::on() {
            return answer;
        }
        let mut call = Call {
            provider: &self.name,
            query,
            started: Instant::now(),
            outcome: None,
        };
        Box::pin(async move {
            let answer = answer.await;
            call.end(&answer);
            answer
        })
    }
}

#[async_trait::async_trait]
impl EmbeddingProvider for MeasuredProvider {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.measured(false, self.inner.embed(texts)).await
    }

    // Written out, because an `async fn` would start the clock at its first
    // poll. That is after the caller's timeout was set, so a call cut off by
    // it could look a moment too short for one ([`Call`]'s drop).
    fn embed_queries<'s, 't, 'a>(
        &'s self,
        texts: &'t [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>>>
    where
        's: 'a,
        't: 'a,
        Self: 'a,
    {
        self.measured(true, self.inner.embed_queries(texts))
    }

    fn model_id(&self) -> &str {
        self.inner.model_id()
    }

    fn dims(&self) -> usize {
        self.inner.dims()
    }

    fn max_input_tokens(&self) -> usize {
        self.inner.max_input_tokens()
    }

    fn batch_size(&self) -> usize {
        self.inner.batch_size()
    }

    fn device(&self) -> Option<DeviceReport> {
        self.inner.device()
    }
}

/// One call, recorded when it is dropped: a timeout drops the future of the
/// call, so nothing after its `await` would run.
struct Call<'a> {
    provider: &'a str,
    query: bool,
    started: Instant,
    /// How the call ended, with the type of its error. `None` until it did.
    outcome: Option<Option<&'static str>>,
}

impl Call<'_> {
    fn end<T>(&mut self, answer: &Result<T>) {
        self.outcome = Some(answer.as_ref().err().map(|e| e.embed_kind().as_str()));
    }
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        let elapsed = self.started.elapsed();
        let error = match self.outcome {
            Some(error) => error,
            // The provider panicked, which is no timeout however long it took.
            None if std::thread::panicking() => return,
            None if self.query && elapsed >= QUERY_EMBED_TIMEOUT => Some("timeout"),
            // Nobody waited for the answer any more: the caller is gone, a
            // shorter limit of its own ran out or the server stops. That
            // says nothing about the provider.
            None => return,
        };
        metrics::embedding_call(self.provider, self.query, error, elapsed);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crystalline_core::config::{EmbeddingsConfig, GlobalConfig};
    use crystalline_core::metrics::testing::{Recording, record_all};
    use crystalline_index::{IndexError, TursoStore};

    use super::*;
    use crate::engine::Engine;
    use crate::query_embed::embed_query;

    /// Answers a text by what it says: an error of that kind, never, or a
    /// vector after half a second. No answer of it is the default of the trait.
    struct Scripted;

    async fn answer(texts: &[String], vector: f32) -> Result<Vec<Vec<f32>>> {
        tokio::time::sleep(Duration::from_millis(500)).await;
        // The word in the message is another kind than the error.
        match texts[0].as_str() {
            "busy" => Err(IndexError::RemoteUnavailable("refused".into())),
            "denied" => Err(IndexError::RemoteRefused("input".into())),
            "bad" => Err(IndexError::Remote("unavailable".into())),
            "broken" => Err(IndexError::Embedding("timeout".into())),
            "silent" => std::future::pending().await,
            "panics" => {
                tokio::time::sleep(QUERY_EMBED_TIMEOUT).await;
                panic!("the provider of this test panics")
            }
            _ => Ok(vec![vec![vector]; texts.len()]),
        }
    }

    #[async_trait::async_trait]
    impl EmbeddingProvider for Scripted {
        async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            answer(texts, 1.0).await
        }
        async fn embed_queries(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            answer(texts, 2.0).await
        }
        fn model_id(&self) -> &str {
            "scripted-model"
        }
        fn dims(&self) -> usize {
            3
        }
        fn max_input_tokens(&self) -> usize {
            77
        }
        fn batch_size(&self) -> usize {
            5
        }
        fn device(&self) -> Option<DeviceReport> {
            Some(DeviceReport::metal())
        }
    }

    fn measured(name: &str) -> Arc<dyn EmbeddingProvider> {
        MeasuredProvider::around(Arc::new(Scripted), name)
    }

    fn record() -> Recording {
        record_all(metrics::Options { domains: false })
    }

    /// Every call, as in `bedrock query timeout 10s`.
    fn calls(recording: &Recording) -> Vec<String> {
        let points = recording.points("crystalline.embedding.duration");
        let told = points.iter().map(|point| {
            let tags: Vec<&str> = point.tags.iter().map(|(_, value)| value.as_str()).collect();
            format!("{} {:.1}s", tags.join(" "), point.value)
        });
        told.collect()
    }

    fn text(text: &str) -> Vec<String> {
        vec![text.to_string()]
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_is_measured_with_its_use_and_the_kind_of_its_error() {
        let recording = record();
        let provider = measured("bedrock");
        assert_eq!(provider.embed(&text("fine")).await.unwrap(), [[1.0]]);
        assert_eq!(
            provider.embed_queries(&text("fine")).await.unwrap(),
            [[2.0]]
        );
        for failing in ["busy", "denied", "bad", "broken"] {
            assert!(provider.embed(&text(failing)).await.is_err());
        }
        assert!(provider.embed_queries(&text("busy")).await.is_err());
        assert_eq!(
            calls(&recording),
            [
                "bedrock background 0.5s",
                "bedrock query 0.5s",
                "bedrock background unavailable 0.5s",
                "bedrock background refused 0.5s",
                "bedrock background input 0.5s",
                "bedrock background input 0.5s",
                "bedrock query unavailable 0.5s",
            ]
        );
    }

    /// Only the limit on a query says something about the provider. Any other
    /// call that is dropped was given up by its caller.
    #[tokio::test(start_paused = true)]
    async fn only_a_query_cut_off_by_its_limit_is_a_timeout() {
        let recording = record();
        let provider = measured("local");
        let embedded = embed_query(provider.as_ref(), "silent", false, "test").await;
        assert_eq!(embedded, None);
        assert_eq!(calls(&recording), ["local query timeout 10.0s"]);

        let silent = text("silent");
        let shorter = QUERY_EMBED_TIMEOUT - Duration::from_millis(1);
        let query = provider.embed_queries(&silent);
        assert!(tokio::time::timeout(shorter, query).await.is_err());
        let background = provider.embed(&silent);
        let longer = QUERY_EMBED_TIMEOUT * 2;
        assert!(tokio::time::timeout(longer, background).await.is_err());
        assert_eq!(calls(&recording).len(), 1);
    }

    /// A panic drops the call too, here after the time a timeout needs.
    #[tokio::test(start_paused = true)]
    async fn a_query_that_panics_is_no_timeout() {
        let recording = record();
        let provider = measured("local");
        let query = tokio::spawn(async move { provider.embed_queries(&text("panics")).await });
        assert!(query.await.unwrap_err().is_panic());
        assert_eq!(calls(&recording), Vec::<String>::new());
    }

    #[tokio::test(start_paused = true)]
    async fn the_provider_inside_answers_every_question() {
        let provider = measured("local");
        assert_eq!(provider.model_id(), "scripted-model");
        assert_eq!(provider.dims(), 3);
        assert_eq!(provider.max_input_tokens(), 77);
        assert_eq!(provider.batch_size(), 5);
        assert_eq!(provider.device(), Some(DeviceReport::metal()));
        // With metrics off too.
        assert_eq!(provider.embed(&text("fine")).await.unwrap(), [[1.0]]);
        assert_eq!(
            provider.embed_queries(&text("fine")).await.unwrap(),
            [[2.0]]
        );
    }

    /// Both ways a provider gets into an engine, under the name it was
    /// configured with. No model id or address is in a tag.
    #[tokio::test(start_paused = true)]
    async fn an_engine_measures_the_provider_it_is_given() {
        let recording = record();
        for (configured, name) in [
            (None, "local"),
            (Some(" bedrock "), "bedrock"),
            (Some("openai"), "openai-compatible"),
            (Some("my-own"), "_OTHER"),
        ] {
            let config = GlobalConfig {
                embeddings: configured.map(|provider| EmbeddingsConfig {
                    provider: provider.to_string(),
                    model: "secret-model".to_string(),
                    endpoint: Some("http://embed.test".to_string()),
                    api_key_env: None,
                    region: None,
                    dimensions: None,
                    background_requests_per_minute: None,
                    acceleration: Default::default(),
                }),
                ..GlobalConfig::default()
            };
            let before = calls(&recording).len();
            let engine = |provider: Option<Arc<dyn EmbeddingProvider>>| {
                let config = config.clone();
                async move {
                    let store = TursoStore::open_in_memory().await.unwrap();
                    Engine::new(
                        Arc::new(crystalline_index::StoreLock::new(store)),
                        config,
                        provider,
                        None,
                    )
                }
            };
            let given = engine(Some(Arc::new(Scripted))).await;
            let installed = engine(None).await;
            assert!(installed.provider().is_none());
            installed.set_provider(Arc::new(Scripted));
            for engine in [given, installed] {
                let provider = engine.provider().unwrap();
                provider.embed(&text("fine")).await.unwrap();
            }
            let expected = format!("{name} background 0.5s");
            assert_eq!(calls(&recording)[before..], [expected.clone(), expected]);
        }
    }
}
