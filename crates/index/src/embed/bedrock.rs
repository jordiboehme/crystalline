//! The Amazon Bedrock embedding provider.
//!
//! Calls `InvokeModel` on a Cohere Embed model (for example the US geo
//! inference profile `us.cohere.embed-v4:0`) through the AWS SDK. The SDK's
//! default chain finds the Region and the credentials: on EKS the pod's role
//! through EKS Pod Identity (or IRSA), elsewhere the environment or a profile.
//! Both are checked once when the provider is built, so a missing role fails at
//! start and not in the middle of an embed pass.
//!
//! Documents go out as `search_document` and queries as `search_query`, at the
//! configured output dimension, and every vector is L2-normalized before it is
//! returned. Throttling and server errors are retried by the SDK in adaptive
//! mode; what is left after that is an error, and the embed pass tries the
//! batch again in its next pass.

use std::time::Duration;

use async_trait::async_trait;
use aws_config::{BehaviorVersion, ConfigLoader};
use aws_sdk_bedrockruntime::Client;
use aws_sdk_bedrockruntime::config::http::HttpResponse;
use aws_sdk_bedrockruntime::config::retry::{RetryConfig, RetryPartition};
use aws_sdk_bedrockruntime::config::timeout::TimeoutConfig;
use aws_sdk_bedrockruntime::config::{ProvideCredentials, Region};
use aws_sdk_bedrockruntime::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_bedrockruntime::operation::invoke_model::InvokeModelError;
use aws_sdk_bedrockruntime::primitives::Blob;
use crystalline_core::config::{BEDROCK_DIMENSIONS, EmbeddingsConfig};
use serde::{Deserialize, Serialize};

use super::{EmbeddingProvider, bedrock_dimensions, configured_model_id};
use crate::error::{IndexError, Result};

/// How many texts one `InvokeModel` call carries: Cohere's limit per call.
pub const BEDROCK_BATCH_SIZE: usize = 96;

/// The most attempts the SDK makes for one call, the first one included.
const MAX_ATTEMPTS: u32 = 6;

/// The SDK's first retry backoff.
const INITIAL_BACKOFF: Duration = Duration::from_millis(500);

/// How long one attempt may take.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long one call may take, all retries included.
const OPERATION_TIMEOUT: Duration = Duration::from_secs(120);

/// The chunk budget in tokens. Cohere Embed v4 takes far more; chunk sizing
/// stays the same as for the other remote provider.
const MAX_INPUT_TOKENS: usize = 8192;

/// The error when the chain finds no credentials.
const NO_CREDENTIALS: &str = "No AWS credentials for Bedrock: give the pod an IAM role (EKS Pod Identity or IRSA) or set AWS credentials in the environment.";

/// The error when the credentials could be had at start but not for a
/// call: the role was taken away, or the Pod Identity agent or IMDS stopped
/// answering.
const CREDENTIALS_GONE: &str =
    "Bedrock could not get AWS credentials: give the pod an IAM role or check EKS Pod Identity.";

/// The causes of failed calls already logged, per kind of failure.
static CALL_CAUSES: std::sync::LazyLock<crystalline_core::log_limit::OncePer> =
    std::sync::LazyLock::new(crystalline_core::log_limit::OncePer::default);

/// The error when neither the config nor the chain names a Region.
const NO_REGION: &str = "No AWS Region for Bedrock: set embeddings.region or AWS_REGION.";

/// An embedding provider backed by Amazon Bedrock.
pub struct BedrockProvider {
    client: Client,
    /// The model or inference profile id sent to Bedrock, trimmed.
    model: String,
    /// The id stored against every vector: the model and its dimension.
    model_id: String,
    dims: usize,
}

/// The retry settings that differ between production and the tests.
struct Tuning {
    initial_backoff: Duration,
    max_backoff: Option<Duration>,
    /// The SDK keeps its retry quota and its adaptive rate limiter per
    /// partition, shared by every client in the process. Production keeps the
    /// SDK's own partition; each test takes one of its own.
    partition: Option<RetryPartition>,
}

impl Tuning {
    fn production() -> Tuning {
        Tuning {
            initial_backoff: INITIAL_BACKOFF,
            max_backoff: None,
            partition: None,
        }
    }
}

impl BedrockProvider {
    /// Build a provider from its configuration. Checks the model and the
    /// dimension, then resolves the Region and the credentials through the AWS
    /// default chain, so a pod without a role fails here.
    pub async fn from_config(cfg: &EmbeddingsConfig) -> Result<BedrockProvider> {
        Self::build(
            cfg,
            aws_config::defaults(BehaviorVersion::latest()),
            Tuning::production(),
        )
        .await
    }

    /// The constructor behind [`from_config`](Self::from_config). Takes the
    /// config loader and the retry tuning, so the tests hand the SDK's default
    /// chain an environment of their own and drive the backoff near zero.
    async fn build(
        cfg: &EmbeddingsConfig,
        loader: ConfigLoader,
        tuning: Tuning,
    ) -> Result<BedrockProvider> {
        // A config built in code skips the checks a loaded one went through.
        let model = cfg.model.trim();
        if model.is_empty() {
            return Err(IndexError::Invalid(
                "embeddings.model must name a Bedrock model, for example us.cohere.embed-v4:0"
                    .into(),
            ));
        }
        let dims = bedrock_dimensions(cfg);
        if !BEDROCK_DIMENSIONS.contains(&dims) {
            return Err(IndexError::Invalid(format!(
                "embeddings.dimensions must be 256, 512, 1024 or 1536 for the bedrock provider, got {dims}"
            )));
        }

        let mut retry = RetryConfig::adaptive()
            .with_max_attempts(MAX_ATTEMPTS)
            .with_initial_backoff(tuning.initial_backoff);
        if let Some(max) = tuning.max_backoff {
            retry = retry.with_max_backoff(max);
        }
        let timeouts = TimeoutConfig::builder()
            .operation_attempt_timeout(ATTEMPT_TIMEOUT)
            .operation_timeout(OPERATION_TIMEOUT)
            .build();
        let mut loader = loader.retry_config(retry).timeout_config(timeouts);
        if let Some(region) = cfg
            .region
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
        {
            loader = loader.region(Region::new(region.to_string()));
        }
        if let Some(endpoint) = cfg
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            loader = loader.endpoint_url(endpoint);
        }
        let sdk = loader.load().await;

        if sdk.region().is_none() {
            return Err(IndexError::Invalid(NO_REGION.into()));
        }
        // Probe the credentials once now, so a pod without a role fails at
        // start. This is only a check: the client resolves its credentials on
        // its own (and caches them) when it signs a request.
        let credentials = sdk
            .credentials_provider()
            .ok_or_else(|| IndexError::RemoteRefused(NO_CREDENTIALS.into()))?;
        if let Err(e) = credentials.provide_credentials().await {
            tracing::warn!(
                cause = %cause_chain(&e),
                "the AWS credential chain found no credentials"
            );
            return Err(IndexError::RemoteRefused(NO_CREDENTIALS.into()));
        }

        let mut config = aws_sdk_bedrockruntime::config::Builder::from(&sdk);
        if let Some(partition) = tuning.partition {
            config = config.retry_partition(partition);
        }
        Ok(BedrockProvider {
            client: Client::from_conf(config.build()),
            model: model.to_string(),
            model_id: configured_model_id(Some(cfg)),
            dims,
        })
    }

    /// Embed `texts` as `input_type`, in calls of at most
    /// [`BEDROCK_BATCH_SIZE`] texts, so a caller with a longer slice is still
    /// served. The call is all or nothing: the vectors of sub-batches already
    /// done are dropped when a later one fails.
    async fn embed_with(&self, texts: &[String], input_type: &str) -> Result<Vec<Vec<f32>>> {
        let mut vectors = Vec::with_capacity(texts.len());
        for batch in texts.chunks(BEDROCK_BATCH_SIZE) {
            vectors.extend(self.invoke(batch, input_type).await?);
        }
        Ok(vectors)
    }

    /// One `InvokeModel` call for at most [`BEDROCK_BATCH_SIZE`] texts.
    async fn invoke(&self, texts: &[String], input_type: &str) -> Result<Vec<Vec<f32>>> {
        let request = CohereRequest {
            texts,
            input_type,
            embedding_types: ["float"],
            output_dimension: self.dims,
            truncate: "RIGHT",
        };
        let body = serde_json::to_vec(&request)?;
        let output = self
            .client
            .invoke_model()
            .model_id(&self.model)
            .content_type("application/json")
            .accept("application/json")
            .body(Blob::new(body))
            .send()
            .await
            .map_err(|e| call_error(e, &self.model))?;

        let response: CohereResponse =
            serde_json::from_slice(output.body().as_ref()).map_err(|e| {
                IndexError::Remote(format!(
                    "Bedrock sent an answer that is not an embedding: {e}"
                ))
            })?;
        let mut vectors = match response.embeddings {
            Embeddings::ByType { float } => float,
            Embeddings::Bare(vectors) => vectors,
        };
        if vectors.len() != texts.len() {
            return Err(IndexError::Remote(format!(
                "Bedrock sent {} vectors for {} texts.",
                vectors.len(),
                texts.len()
            )));
        }
        for vector in &mut vectors {
            if vector.len() != self.dims {
                return Err(IndexError::Remote(format!(
                    "Bedrock sent a vector of length {}, expected {}.",
                    vector.len(),
                    self.dims
                )));
            }
            normalize(vector);
        }
        Ok(vectors)
    }
}

/// Scale `vector` to unit length. A zero vector stays as it is.
fn normalize(vector: &mut [f32]) {
    let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in vector.iter_mut() {
            *x /= norm;
        }
    }
}

/// The sentence for an error the SDK gave up on, after its own retries. Its
/// kind is [`IndexError::RemoteUnavailable`], so the background pass pauses.
fn busy(kind: &str) -> IndexError {
    IndexError::RemoteUnavailable(format!(
        "Bedrock is busy or unreachable ({kind}), the batch is tried again in the next pass."
    ))
}

/// One plain sentence for a failed `InvokeModel` call, never the SDK's debug
/// text. The error's variant carries the kind the background pass reads:
/// busy or unreachable is [`IndexError::RemoteUnavailable`]; access denied, a
/// model that is not there or not enabled and a request that could not be
/// signed is [`IndexError::RemoteRefused`]; a request Bedrock found wrong
/// (this batch's text) is [`IndexError::Remote`].
fn call_error(err: SdkError<InvokeModelError, HttpResponse>, model: &str) -> IndexError {
    // A failure before an answer came (credentials, DNS, TLS, a refused
    // connection, a timeout) gets a short sentence; its cause goes to the
    // log, at most once per kind every ten minutes.
    if !matches!(err, SdkError::ServiceError(_)) {
        let credentials = is_credentials_failure(&err);
        let kind = match &err {
            _ if credentials => "credentials",
            SdkError::TimeoutError(_) => "timeout",
            SdkError::DispatchFailure(_) => "connection",
            SdkError::ResponseError(_) => "response",
            _ => "request",
        };
        match CALL_CAUSES.decide_now(kind) {
            Some(suppressed) => tracing::warn!(
                kind,
                suppressed,
                cause = %cause_chain(&err),
                "the Bedrock call failed"
            ),
            None => tracing::debug!(
                kind,
                cause = %cause_chain(&err),
                "the Bedrock call failed"
            ),
        }
        // Every later call fails the same way until an operator acts, so
        // it is a refusal: the pass takes the long pause.
        if credentials {
            return IndexError::RemoteRefused(CREDENTIALS_GONE.into());
        }
    }
    match err {
        SdkError::ServiceError(context) => {
            let status = context.raw().status().as_u16();
            let err = context.into_err();
            let rejected = || {
                format!(
                    "Bedrock rejected the request: {}",
                    err.message().or(err.code()).unwrap_or("no reason given")
                )
            };
            match &err {
                InvokeModelError::AccessDeniedException(_) => IndexError::RemoteRefused(format!(
                    "Bedrock refused access: the role needs bedrock:InvokeModel on the inference profile {model} and on the foundation model in every Region the profile routes to (for us.cohere.embed-v4:0: us-east-1, us-east-2 and us-west-2)."
                )),
                // The model is not there or not enabled: every batch fails
                // the same way until an operator acts.
                InvokeModelError::ResourceNotFoundException(_) => {
                    IndexError::RemoteRefused(rejected())
                }
                InvokeModelError::ValidationException(_)
                | InvokeModelError::ModelErrorException(_) => IndexError::Remote(rejected()),
                InvokeModelError::ThrottlingException(_) => busy("throttled"),
                InvokeModelError::ServiceQuotaExceededException(_) => busy("quota exceeded"),
                InvokeModelError::ModelNotReadyException(_) => busy("model not ready"),
                InvokeModelError::ModelTimeoutException(_) => busy("model timeout"),
                InvokeModelError::ServiceUnavailableException(_) => busy("service unavailable"),
                InvokeModelError::InternalServerException(_) => busy("internal error"),
                _ if status == 429 => busy("throttled"),
                _ if status >= 500 => busy(&format!("HTTP {status}")),
                _ if status == 401 || status == 403 => IndexError::RemoteRefused(rejected()),
                _ => IndexError::Remote(rejected()),
            }
        }
        SdkError::TimeoutError(_) => busy("timeout"),
        SdkError::DispatchFailure(failure) => {
            if failure.is_timeout() {
                busy("timeout")
            } else {
                busy("connection failed")
            }
        }
        SdkError::ResponseError(_) => busy("unreadable response"),
        // A request that could not be built or signed, which every later
        // batch hits too. Its cause is logged above.
        _ => IndexError::RemoteRefused("The Bedrock request could not be built.".into()),
    }
}

/// Whether `err` or anything in its source chain is the SDK's credentials
/// error: the identity is resolved while the request is signed, so such a
/// failure comes back as a dispatch failure, never as a construction one.
fn is_credentials_failure(err: &(dyn std::error::Error + 'static)) -> bool {
    let mut source = Some(err);
    while let Some(e) = source {
        if e.downcast_ref::<aws_credential_types::provider::error::CredentialsError>()
            .is_some()
        {
            return true;
        }
        source = e.source();
    }
    false
}

/// An error's Display and its source chain on one line, for the log beside a
/// fixed sentence. The SDK's errors carry no secrets.
fn cause_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut chain = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        chain.push_str(": ");
        chain.push_str(&cause.to_string());
        source = cause.source();
    }
    chain
}

/// The Cohere Embed request body.
#[derive(Serialize)]
struct CohereRequest<'a> {
    texts: &'a [String],
    input_type: &'a str,
    embedding_types: [&'a str; 1],
    output_dimension: usize,
    truncate: &'a str,
}

#[derive(Deserialize)]
struct CohereResponse {
    embeddings: Embeddings,
}

/// `embeddings.float` when the request names `embedding_types`, a bare list
/// of vectors otherwise.
#[derive(Deserialize)]
#[serde(untagged)]
enum Embeddings {
    ByType { float: Vec<Vec<f32>> },
    Bare(Vec<Vec<f32>>),
}

#[async_trait]
impl EmbeddingProvider for BedrockProvider {
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.embed_with(texts, "search_document").await
    }

    async fn embed_queries(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.embed_with(texts, "search_query").await
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dims(&self) -> usize {
        self.dims
    }

    fn max_input_tokens(&self) -> usize {
        MAX_INPUT_TOKENS
    }

    fn batch_size(&self) -> usize {
        BEDROCK_BATCH_SIZE
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use aws_sdk_bedrockruntime::config::Credentials;
    // `os_shim_internal` is an internal SDK seam (it fakes the environment and
    // the file system for the credential chain); an SDK bump may break it.
    use aws_types::os_shim_internal::{Env, Fs};
    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    use super::*;
    use crate::embed::EmbedErrorKind;

    const MODEL: &str = "us.cohere.embed-v4:0";

    /// One call the fake Bedrock received.
    #[derive(Clone, Debug)]
    struct Seen {
        /// The model id from the path, percent-decoded.
        model: String,
        body: Value,
        authorization: String,
        security_token: String,
    }

    /// Decides the answer to call `n` (counted from 0) with the request body.
    type Script = Arc<dyn Fn(usize, &Value) -> Response + Send + Sync>;

    #[derive(Clone)]
    struct Fake {
        calls: Arc<AtomicUsize>,
        seen: Arc<Mutex<Vec<Seen>>>,
        script: Script,
    }

    impl Fake {
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    fn header(headers: &HeaderMap, name: &str) -> String {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    }

    /// The SDK's `InvokeModel` route: `POST /model/{modelId}/invoke`.
    async fn invoke(
        State(fake): State<Fake>,
        Path(model): Path<String>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let n = fake.calls.fetch_add(1, Ordering::SeqCst);
        let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        fake.seen.lock().unwrap().push(Seen {
            model,
            body: body.clone(),
            authorization: header(&headers, "authorization"),
            security_token: header(&headers, "x-amz-security-token"),
        });
        (fake.script)(n, &body)
    }

    /// Serve `router` on an ephemeral localhost port and return its base URL.
    async fn spawn(router: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        format!("http://{addr}")
    }

    async fn fake_bedrock(
        script: impl Fn(usize, &Value) -> Response + Send + Sync + 'static,
    ) -> (String, Fake) {
        let fake = Fake {
            calls: Arc::new(AtomicUsize::new(0)),
            seen: Arc::new(Mutex::new(Vec::new())),
            script: Arc::new(script),
        };
        let app = Router::new()
            .route("/model/{model}/invoke", post(invoke))
            .with_state(fake.clone());
        (spawn(app).await, fake)
    }

    /// Cohere's answer to a request: one vector per text, each as long as the
    /// requested dimension and starting `3, 4`, so its norm is 5.
    fn vectors_for(body: &Value, count: Option<usize>) -> Value {
        let texts = body["texts"].as_array().map_or(0, Vec::len);
        let dims = body["output_dimension"].as_u64().unwrap_or(4) as usize;
        let mut vector = vec![0.0f32; dims];
        vector[0] = 3.0;
        vector[1] = 4.0;
        json!(vec![vector; count.unwrap_or(texts)])
    }

    /// The success shape with `embedding_types` set: `embeddings.float`.
    fn answer(_n: usize, body: &Value) -> Response {
        axum::Json(json!({
            "id": "test",
            "embeddings": { "float": vectors_for(body, None) },
            "texts": body["texts"],
            "response_type": "embeddings_by_type",
        }))
        .into_response()
    }

    /// An error the way Bedrock sends one: the status, the error type in
    /// `x-amzn-ErrorType` and the message in the body.
    fn failure(status: StatusCode, kind: &str, message: &str) -> Response {
        (
            status,
            [
                ("x-amzn-errortype", kind.to_string()),
                ("content-type", "application/json".to_string()),
            ],
            json!({ "message": message }).to_string(),
        )
            .into_response()
    }

    fn cfg(endpoint: &str, dimensions: Option<usize>) -> EmbeddingsConfig {
        EmbeddingsConfig {
            provider: "bedrock".to_string(),
            model: MODEL.to_string(),
            endpoint: Some(endpoint.to_string()),
            api_key_env: None,
            region: Some("us-west-2".to_string()),
            dimensions,
            background_requests_per_minute: None,
            acceleration: Default::default(),
        }
    }

    /// Near-zero backoff and a retry partition of the test's own.
    fn tuning(partition: &'static str) -> Tuning {
        Tuning {
            initial_backoff: Duration::from_millis(1),
            max_backoff: Some(Duration::from_millis(1)),
            partition: Some(RetryPartition::new(partition)),
        }
    }

    /// The SDK's default chain over an environment and a file system of the
    /// test's own, so the host's AWS settings and files are never read.
    fn loader(env: &[(&str, &str)], files: &[(&str, &str)]) -> ConfigLoader {
        aws_config::defaults(BehaviorVersion::latest())
            .env(Env::from_slice(env))
            .fs(Fs::from_slice(files))
    }

    /// A loader with fixed test credentials, for the tests that are not about
    /// the credential chain.
    fn static_loader() -> ConfigLoader {
        loader(&[("AWS_EC2_METADATA_DISABLED", "true")], &[])
            .credentials_provider(Credentials::new("AKIDTEST", "secret", None, None, "test"))
    }

    async fn provider(
        base: &str,
        dimensions: Option<usize>,
        partition: &'static str,
    ) -> BedrockProvider {
        BedrockProvider::build(&cfg(base, dimensions), static_loader(), tuning(partition))
            .await
            .unwrap()
    }

    fn texts(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("text {i}")).collect()
    }

    #[tokio::test]
    async fn documents_go_out_as_search_document_with_the_configured_dimension() {
        let (base, fake) = fake_bedrock(answer).await;
        let provider = provider(&base, Some(512), "documents").await;

        let vectors = provider
            .embed(&["a".to_string(), "b".to_string()])
            .await
            .unwrap();

        assert_eq!(vectors.len(), 2);
        assert!(vectors.iter().all(|v| v.len() == 512));
        let seen = fake.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].model, MODEL);
        assert_eq!(
            seen[0].body,
            json!({
                "texts": ["a", "b"],
                "input_type": "search_document",
                "embedding_types": ["float"],
                "output_dimension": 512,
                "truncate": "RIGHT",
            })
        );
    }

    #[tokio::test]
    async fn queries_go_out_as_search_query() {
        let (base, fake) = fake_bedrock(answer).await;
        let provider = provider(&base, None, "queries").await;

        provider.embed_queries(&["q".to_string()]).await.unwrap();

        let body = &fake.seen()[0].body;
        assert_eq!(body["input_type"], "search_query");
        assert_eq!(body["output_dimension"], 1024);
    }

    #[tokio::test]
    async fn the_returned_vectors_are_unit_length() {
        let (base, _fake) = fake_bedrock(answer).await;
        let provider = provider(&base, Some(256), "unit-length").await;

        let vectors = provider.embed(&texts(3)).await.unwrap();

        for v in &vectors {
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            assert!((norm - 1.0).abs() < 1e-6, "norm {norm}");
            assert!((v[0] - 0.6).abs() < 1e-6 && (v[1] - 0.8).abs() < 1e-6);
        }
    }

    #[tokio::test]
    async fn a_bare_embeddings_list_is_read_too() {
        let (base, _fake) = fake_bedrock(|_, body| {
            axum::Json(json!({ "embeddings": vectors_for(body, None) })).into_response()
        })
        .await;
        let provider = provider(&base, Some(256), "bare-list").await;

        let vectors = provider.embed(&texts(2)).await.unwrap();

        assert_eq!(vectors.len(), 2);
        assert!((vectors[1][1] - 0.8).abs() < 1e-6);
    }

    #[tokio::test]
    async fn a_throttled_call_is_retried_and_then_succeeds() {
        let (base, fake) = fake_bedrock(|n, body| {
            if n < 2 {
                failure(
                    StatusCode::TOO_MANY_REQUESTS,
                    "ThrottlingException",
                    "Too many requests, please wait before trying again.",
                )
            } else {
                answer(n, body)
            }
        })
        .await;
        let provider = provider(&base, None, "throttled-once").await;
        let started = Instant::now();

        let vectors = provider.embed(&texts(1)).await.unwrap();

        assert_eq!(vectors.len(), 1);
        assert_eq!(fake.calls(), 3, "two throttled calls, then the answer");
        // The backoff is near zero here, but the adaptive mode's client rate
        // limiter switches on with the first throttle and then holds each
        // retry for about two seconds. That wait is production behaviour, so
        // the test keeps it and only checks that nothing waits far longer.
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    #[tokio::test]
    async fn throttling_past_the_retries_is_an_error_that_says_so() {
        let (base, fake) = fake_bedrock(|_, _| {
            failure(
                StatusCode::TOO_MANY_REQUESTS,
                "ThrottlingException",
                "Too many requests, please wait before trying again.",
            )
        })
        .await;
        let provider = provider(&base, None, "throttled-always").await;

        let err = provider.embed(&texts(1)).await.unwrap_err().to_string();

        assert!(
            err.contains(
                "Bedrock is busy or unreachable (throttled), the batch is tried again in the next pass."
            ),
            "{err}"
        );
        assert_eq!(fake.calls(), 6, "the first call and five retries");
    }

    #[tokio::test]
    async fn throttling_past_the_retries_is_unavailable() {
        let (base, _fake) = fake_bedrock(|_, _| {
            failure(
                StatusCode::TOO_MANY_REQUESTS,
                "ThrottlingException",
                "Too many requests.",
            )
        })
        .await;
        let provider = provider(&base, None, "throttled-kind").await;

        let err = provider.embed(&texts(1)).await.unwrap_err();

        assert_eq!(err.embed_kind(), EmbedErrorKind::Unavailable);
    }

    #[tokio::test]
    async fn service_unavailable_past_the_retries_is_busy() {
        for (status, code, partition) in [
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "ServiceUnavailableException",
                "unavailable-always",
            ),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "ModelNotReadyException",
                "not-ready-always",
            ),
            (
                StatusCode::BAD_GATEWAY,
                "SomethingUnmodelled",
                "bad-gateway",
            ),
        ] {
            let (base, fake) =
                fake_bedrock(move |_, _| failure(status, code, "Try again later.")).await;
            let provider = provider(&base, None, partition).await;

            let err = provider.embed(&texts(1)).await.unwrap_err();
            assert_eq!(err.embed_kind(), EmbedErrorKind::Unavailable, "{code}");
            let err = err.to_string();

            assert!(
                err.contains("Bedrock is busy or unreachable ("),
                "{code}: {err}"
            );
            assert!(
                err.contains("the batch is tried again in the next pass."),
                "{code}: {err}"
            );
            assert_eq!(fake.calls(), 6, "{code}: the first call and five retries");
        }
    }

    #[tokio::test]
    async fn access_denied_is_not_retried_and_names_the_three_regions() {
        let (base, fake) = fake_bedrock(|_, _| {
            failure(
                StatusCode::FORBIDDEN,
                "AccessDeniedException",
                "User is not authorized to perform: bedrock:InvokeModel",
            )
        })
        .await;
        let provider = provider(&base, None, "access-denied").await;

        let err = provider.embed(&texts(1)).await.unwrap_err();
        assert_eq!(err.embed_kind(), EmbedErrorKind::Refused);
        let err = err.to_string();

        assert!(
            err.contains(
                "Bedrock refused access: the role needs bedrock:InvokeModel on the inference profile us.cohere.embed-v4:0 and on the foundation model in every Region the profile routes to (for us.cohere.embed-v4:0: us-east-1, us-east-2 and us-west-2)."
            ),
            "{err}"
        );
        assert_eq!(fake.calls(), 1, "access denied is never retried");
    }

    #[tokio::test]
    async fn a_validation_error_carries_bedrocks_message_and_is_not_retried() {
        let (base, fake) = fake_bedrock(|_, _| {
            failure(
                StatusCode::BAD_REQUEST,
                "ValidationException",
                "Malformed input request, please reformat your input and try again.",
            )
        })
        .await;
        let provider = provider(&base, None, "validation").await;

        let err = provider.embed(&texts(1)).await.unwrap_err();
        assert_eq!(err.embed_kind(), EmbedErrorKind::Input);
        let err = err.to_string();

        assert!(
            err.contains(
                "Bedrock rejected the request: Malformed input request, please reformat your input and try again."
            ),
            "{err}"
        );
        assert_eq!(fake.calls(), 1);
    }

    #[tokio::test]
    async fn a_model_that_is_not_there_is_refused() {
        let (base, fake) = fake_bedrock(|_, _| {
            failure(
                StatusCode::NOT_FOUND,
                "ResourceNotFoundException",
                "Model not found.",
            )
        })
        .await;
        let provider = provider(&base, None, "not-found").await;

        let err = provider.embed(&texts(1)).await.unwrap_err();

        assert_eq!(err.embed_kind(), EmbedErrorKind::Refused);
        assert!(
            err.to_string()
                .contains("Bedrock rejected the request: Model not found."),
            "{err}"
        );
        assert_eq!(fake.calls(), 1);
    }

    #[tokio::test]
    async fn a_wrong_vector_count_is_an_error() {
        let (base, _fake) = fake_bedrock(|_, body| {
            axum::Json(json!({ "embeddings": { "float": vectors_for(body, Some(1)) } }))
                .into_response()
        })
        .await;
        let provider = provider(&base, None, "wrong-count").await;

        let err = provider.embed(&texts(2)).await.unwrap_err().to_string();

        assert!(err.contains("1 vectors for 2 texts"), "{err}");
    }

    #[tokio::test]
    async fn a_vector_of_the_wrong_length_is_an_error() {
        let (base, _fake) = fake_bedrock(|_, _| {
            axum::Json(json!({ "embeddings": { "float": [[3.0, 4.0, 0.0]] } })).into_response()
        })
        .await;
        let provider = provider(&base, Some(256), "wrong-length").await;

        let err = provider.embed(&texts(1)).await.unwrap_err().to_string();

        assert!(err.contains("length 3") && err.contains("256"), "{err}");
    }

    #[tokio::test]
    async fn more_than_96_texts_go_out_in_calls_of_96() {
        let (base, fake) = fake_bedrock(answer).await;
        let provider = provider(&base, Some(256), "split").await;

        let vectors = provider.embed(&texts(200)).await.unwrap();

        assert_eq!(vectors.len(), 200);
        let sizes: Vec<usize> = fake
            .seen()
            .iter()
            .map(|s| s.body["texts"].as_array().unwrap().len())
            .collect();
        assert_eq!(sizes, vec![96, 96, 8]);
        assert_eq!(fake.seen()[2].body["texts"][7], "text 199");
    }

    #[tokio::test]
    async fn model_id_dims_and_batch_size_follow_the_config() {
        let (base, _fake) = fake_bedrock(answer).await;
        let mut config = cfg(&base, Some(512));
        config.model = format!("  {MODEL} ");
        let provider = BedrockProvider::build(&config, static_loader(), tuning("model-id"))
            .await
            .unwrap();

        assert_eq!(provider.model_id(), "us.cohere.embed-v4:0@512");
        assert_eq!(provider.model_id(), configured_model_id(Some(&config)));
        assert_eq!(provider.dims(), 512);
        assert_eq!(provider.batch_size(), 96);
        assert_eq!(provider.max_input_tokens(), 8192);
    }

    #[tokio::test]
    async fn a_config_built_in_code_is_checked_again() {
        let mut config = cfg("http://127.0.0.1:9", Some(300));
        let err = BedrockProvider::build(&config, static_loader(), tuning("check-dims"))
            .await
            .err()
            .expect("300 is no Bedrock dimension")
            .to_string();
        assert!(err.contains("256, 512, 1024 or 1536"), "{err}");

        config.dimensions = None;
        config.model = "  ".to_string();
        let err = BedrockProvider::build(&config, static_loader(), tuning("check-model"))
            .await
            .err()
            .expect("a blank model is refused")
            .to_string();
        assert!(err.contains("embeddings.model"), "{err}");
    }

    #[tokio::test]
    async fn no_credentials_fail_at_start_with_one_sentence() {
        // No credentials in the environment, no profile files and no instance
        // metadata: the chain has nothing to offer.
        let started = Instant::now();
        let err = BedrockProvider::build(
            &cfg("http://127.0.0.1:9", None),
            loader(&[("AWS_EC2_METADATA_DISABLED", "true")], &[]),
            tuning("no-credentials"),
        )
        .await
        .err()
        .expect("no credentials must fail at start")
        .to_string();

        assert!(err.contains(NO_CREDENTIALS), "{err}");
        assert!(
            !err.contains("CredentialsNotLoaded"),
            "no SDK debug text: {err}"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn no_region_fails_at_start_with_one_sentence() {
        let mut config = cfg("http://127.0.0.1:9", None);
        config.region = None;
        let err = BedrockProvider::build(
            &config,
            loader(&[("AWS_EC2_METADATA_DISABLED", "true")], &[]),
            tuning("no-region"),
        )
        .await
        .err()
        .expect("no Region must fail at start")
        .to_string();

        assert!(err.contains(NO_REGION), "{err}");
    }

    #[tokio::test]
    async fn the_region_can_come_from_the_environment() {
        let (base, _fake) = fake_bedrock(answer).await;
        let mut config = cfg(&base, None);
        config.region = None;
        let loader = loader(
            &[
                ("AWS_EC2_METADATA_DISABLED", "true"),
                ("AWS_REGION", "us-west-2"),
            ],
            &[],
        )
        .credentials_provider(Credentials::new("AKIDTEST", "secret", None, None, "test"));

        let provider = BedrockProvider::build(&config, loader, tuning("region-env"))
            .await
            .unwrap();

        assert_eq!(provider.embed(&texts(1)).await.unwrap().len(), 1);
    }

    /// The Pod Identity agent's answer, served only to a caller that sends the
    /// pod's token.
    async fn pod_identity_agent(
        State((token, calls)): State<(String, Arc<AtomicUsize>)>,
        headers: HeaderMap,
    ) -> Response {
        calls.fetch_add(1, Ordering::SeqCst);
        if header(&headers, "authorization") != token {
            return (StatusCode::UNAUTHORIZED, "wrong token").into_response();
        }
        let expiration = crystalline_core::time::now()
            .saturating_add(crystalline_core::time::saturating_seconds(3600))
            .rfc3339_secs_z();
        axum::Json(json!({
            "AccessKeyId": "AKIDPOD",
            "SecretAccessKey": "s",
            "Token": "t",
            "Expiration": expiration,
        }))
        .into_response()
    }

    #[tokio::test]
    async fn credentials_come_from_a_pod_identity_endpoint() {
        // EKS Pod Identity sets these two variables in the pod: the agent's
        // address and the file with the pod's service account token. The
        // agent sits on a link-local address in a cluster; the SDK allows
        // plain HTTP to loopback too, which is where the fake runs.
        const TOKEN_FILE: &str =
            "/var/run/secrets/pods.eks.amazonaws.com/serviceaccount/eks-pod-identity-token";
        const TOKEN: &str = "pod-identity-token";
        let agent_calls = Arc::new(AtomicUsize::new(0));
        let agent = spawn(
            Router::new()
                .route("/v1/credentials", get(pod_identity_agent))
                .with_state((TOKEN.to_string(), agent_calls.clone())),
        )
        .await;
        let (base, fake) = fake_bedrock(answer).await;
        let full_uri = format!("{agent}/v1/credentials");
        let loader = loader(
            &[
                ("AWS_CONTAINER_CREDENTIALS_FULL_URI", &full_uri),
                ("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE", TOKEN_FILE),
                ("AWS_EC2_METADATA_DISABLED", "true"),
            ],
            &[(TOKEN_FILE, TOKEN)],
        );

        let provider = BedrockProvider::build(&cfg(&base, None), loader, tuning("pod-identity"))
            .await
            .unwrap();
        provider.embed(&texts(1)).await.unwrap();

        assert!(agent_calls.load(Ordering::SeqCst) >= 1);
        let seen = &fake.seen()[0];
        assert!(
            seen.authorization.contains("Credential=AKIDPOD/"),
            "signed with the pod's key: {}",
            seen.authorization
        );
        assert_eq!(seen.security_token, "t");
    }

    /// Collects what a test's subscriber writes.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Sink {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Credentials that are there at start and gone afterwards, as when the
    /// Pod Identity agent stops answering or a role is taken away.
    #[derive(Debug)]
    struct GoneAfterStart(AtomicUsize);

    impl ProvideCredentials for GoneAfterStart {
        fn provide_credentials<'a>(
            &'a self,
        ) -> aws_credential_types::provider::future::ProvideCredentials<'a>
        where
            Self: 'a,
        {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            aws_credential_types::provider::future::ProvideCredentials::ready(if n == 0 {
                Ok(Credentials::new("AKIDTEST", "secret", None, None, "test"))
            } else {
                Err(
                    aws_credential_types::provider::error::CredentialsError::provider_error(
                        "the pod identity agent did not answer",
                    ),
                )
            })
        }
    }

    /// A call whose credentials cannot be had is refused, not busy, so the
    /// pass takes the long pause; the sentence says credentials, and the
    /// cause is in the log and not in the sentence.
    #[tokio::test]
    async fn a_credentials_failure_at_call_time_is_refused_and_its_cause_logged() {
        let (base, fake) = fake_bedrock(answer).await;
        let loader = loader(&[("AWS_EC2_METADATA_DISABLED", "true")], &[])
            .credentials_provider(GoneAfterStart(AtomicUsize::new(0)));
        let provider = BedrockProvider::build(&cfg(&base, None), loader, tuning("gone-creds"))
            .await
            .unwrap();

        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let err = provider.embed(&texts(1)).await.unwrap_err();
        assert_eq!(fake.calls(), 0, "nothing was sent");
        assert_eq!(err.embed_kind(), EmbedErrorKind::Refused, "{err}");
        let text = err.to_string();
        assert!(text.contains("credentials"), "{text}");
        assert!(!text.contains("pod identity agent"), "{text}");
        let logged = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            logged.contains("WARN") && logged.contains("the pod identity agent did not answer"),
            "{logged}"
        );
    }

    /// A connection that fails names its cause in the log, never in the
    /// sentence.
    #[tokio::test]
    async fn a_refused_connection_logs_its_cause() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let provider = provider(&base, None, "refused-conn").await;

        let sink = Sink::default();
        let writer = sink.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let err = provider.embed(&texts(1)).await.unwrap_err();
        assert_eq!(err.embed_kind(), EmbedErrorKind::Unavailable, "{err}");
        let logged = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            logged.contains("WARN") && logged.to_lowercase().contains("refused"),
            "{logged}"
        );
    }
}
