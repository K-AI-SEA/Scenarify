use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::{BoxFuture, try_join_all};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Method, Request, Url};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::config::Config;
use crate::error::{Error, Outcome, Result};
use crate::eventually::eventually;
use crate::json::{self, Variables};
use crate::mock_server::MockServer;
use crate::runtime::{block_on, catch, on_runtime};
use crate::scenario::Scenario;

/// The setting that holds the service's base URL.
pub const BASE_URL_KEY: &str = "SvcHttpUrl";
/// The setting that holds MockServer's base URL.
pub const MOCK_SERVER_URL_KEY: &str = "MockServerBaseUri";

/// Something started with the fixture, before the mock files load and the service is waited for: a stream recorder, say.
pub trait FixtureFeature: Any + Send + Sync {
    /// Starts it. Called once, in the order features are listed.
    fn start<'a>(&'a self, fixture: &'a Fixture) -> BoxFuture<'a, Result<()>>;

    /// Stops it. Only [`Fixture::stop`] calls this.
    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// Decides when the service is ready, in place of polling its health path.
#[derive(Clone)]
pub struct Readiness(Arc<dyn Fn(Fixture) -> BoxFuture<'static, Result<()>> + Send + Sync>);

impl Readiness {
    /// Ready when the closure returns `true` or `Ok`; it is asked again until then.
    pub fn new<F, R>(check: impl Fn(Fixture) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = R> + Send + 'static,
        R: Outcome,
    {
        Self(Arc::new(move |fixture| {
            let check = check(fixture);
            Box::pin(async move { check.await.into_result() })
        }))
    }

    /// Ready at once.
    #[must_use]
    pub fn none() -> Self {
        Self::new(|_| async {})
    }
}

/// What a [`Fixture`] needs to know about the service under test.
#[expect(clippy::struct_excessive_bools, reason = "independent switches with defaults, set by name")]
#[derive(Clone)]
pub struct FixtureOptions {
    /// Use MockServer: wait for it, reset it and load `mock_server_files`.
    pub mock_server: bool,
    /// Reset MockServer at the start. Turn off when several test binaries share one at the same time.
    pub reset_mock_server: bool,
    /// Expectation files loaded after the features start.
    pub mock_server_files: Vec<String>,
    /// Scopes sent when a step gives none; tokens expand.
    pub default_scopes: Option<String>,
    /// The brand sent, and the `{{brand}}` token. The setting `TestBrand` overrides it.
    pub brand: String,
    /// Give every scenario its own brand, for services that key everything by brand.
    pub unique_brand_per_scenario: bool,
    /// Started before the mock files load.
    pub features: Vec<Arc<dyn FixtureFeature>>,
    /// Default settings, overridden by the environment; see [`Config`].
    pub config: HashMap<String, String>,
    /// Other services a test calls: name to the setting that holds the base URL.
    pub services: HashMap<String, String>,
    /// Headers every step sends, such as `Authorization` through a gateway.
    pub default_headers: HashMap<String, String>,
    /// Send the `auth-claim-scopes`, `brand` and `userId` headers. Turn off when a gateway sets them from a token.
    pub send_identity_headers: bool,
    /// False for a worker with no HTTP listener; its health is then not polled.
    pub serves_http: bool,
    /// Replaces the health poll.
    pub readiness: Option<Readiness>,
    /// The path polled until it answers 2xx.
    pub health_path: String,
    /// How long each start-up phase may take: MockServer, each feature, then the service.
    pub startup_timeout: Duration,
}

impl Default for FixtureOptions {
    fn default() -> Self {
        Self {
            mock_server: false,
            reset_mock_server: true,
            mock_server_files: Vec::new(),
            default_scopes: None,
            brand: "testBrand".to_owned(),
            unique_brand_per_scenario: false,
            features: Vec::new(),
            config: HashMap::new(),
            services: HashMap::new(),
            default_headers: HashMap::new(),
            send_identity_headers: true,
            serves_http: true,
            readiness: None,
            health_path: "health".to_owned(),
            startup_timeout: Duration::from_secs(120),
        }
    }
}

type CachedSetup = Arc<OnceCell<Result<Arc<dyn Any + Send + Sync>>>>;

/// The service under test and everything around it, shared by every test in the binary. Cloning gives another handle.
///
/// ```no_run
/// use std::sync::LazyLock;
/// use scenarify::{Fixture, FixtureOptions, http};
///
/// static FIXTURE: LazyLock<Fixture> =
///     LazyLock::new(|| Fixture::start(FixtureOptions { mock_server: true, ..Default::default() }));
///
/// #[test]
/// fn lists_orders() {
///     FIXTURE.scenario().when(http::get("v1/orders/{{brand}}")).then_status(200).run();
/// }
/// ```
///
/// Rust never drops a static, so the fixture is not stopped at the end; use [`Fixture::stop`] where that matters.
#[derive(Clone)]
pub struct Fixture(Arc<Inner>);

// A test may catch a panic around a fixture: its only mutable state is behind locks that recover from one.
impl std::panic::UnwindSafe for Fixture {}
impl std::panic::RefUnwindSafe for Fixture {}

struct Inner {
    options: FixtureOptions,
    config: Config,
    brand: String,
    http: Client,
    default_headers: HeaderMap,
    base_url: Url,
    services: HashMap<String, Url>,
    mock_server: Option<MockServer>,
    once: Mutex<HashMap<String, CachedSetup>>,
}

/// The headers that say who is calling; an empty one is not sent.
pub(crate) struct Identity {
    pub(crate) scopes: String,
    pub(crate) user: String,
    pub(crate) brand: String,
}

impl Fixture {
    /// Builds the fixture and waits until everything is ready.
    ///
    /// # Panics
    /// When a setting is missing or something does not become ready.
    #[must_use]
    #[track_caller]
    pub fn start(options: FixtureOptions) -> Self {
        let fixture = Self::unstarted(options).unwrap_or_else(|e| panic!("The fixture is not configured: {e}"));
        if let Err(e) = block_on(fixture.initialize()) {
            panic!("The fixture did not start: {e}");
        }
        fixture
    }

    /// Reads the settings without touching the network. Call [`Fixture::initialize`] before running scenarios.
    ///
    /// # Errors
    /// When a setting is missing or not valid.
    pub fn unstarted(options: FixtureOptions) -> Result<Self> {
        let defaults = [
            (BASE_URL_KEY, "http://localhost:53105"),
            (MOCK_SERVER_URL_KEY, "http://localhost:1090"),
            ("TestBrand", options.brand.as_str()),
        ];
        let defaults = defaults.map(|(name, value)| (name.to_owned(), value.to_owned()));
        let config = Config::from_environment(defaults.into_iter().chain(options.config.clone()));
        let setting = |name: &str| config.get(name).ok_or_else(|| Error::new(format!("the setting '{name}' is missing")));

        let mut services = HashMap::new();
        for (name, key) in &options.services {
            services
                .insert(name.clone(), base_url(key, setting(key).map_err(|e| Error::new(format!("service '{name}': {e}")))?)?);
        }
        let mut default_headers = HeaderMap::new();
        for (name, value) in &options.default_headers {
            insert_header(&mut default_headers, name, value)?;
        }
        let http = Client::builder().timeout(Duration::from_secs(60)).build()?;
        let mock_server =
            if options.mock_server { Some(MockServer::new(http.clone(), setting(MOCK_SERVER_URL_KEY)?)) } else { None };
        Ok(Self(Arc::new(Inner {
            brand: setting("TestBrand")?.to_owned(),
            base_url: base_url(BASE_URL_KEY, setting(BASE_URL_KEY)?)?,
            http,
            default_headers,
            services,
            mock_server,
            config,
            options,
            once: Mutex::default(),
        })))
    }

    /// Waits for MockServer, starts the features, loads the mock files, then waits for the services.
    ///
    /// The files load after the features so that a recorder is already listening when the service reads its mocks.
    ///
    /// # Errors
    /// When something does not become ready in time.
    pub async fn initialize(&self) -> Result<()> {
        let fixture = self.clone();
        on_runtime(async move { fixture.start_up().await }).await
    }

    async fn start_up(&self) -> Result<()> {
        let started = Instant::now();
        let options = &self.0.options;
        if let Some(mock) = &self.0.mock_server {
            mock.wait_until_ready(options.startup_timeout).await?;
            if options.reset_mock_server {
                mock.reset().await?;
            }
        }
        for (index, feature) in options.features.iter().enumerate() {
            tokio::time::timeout(options.startup_timeout, catch(feature.start(self))).await.map_err(|_| {
                Error::new(format!("feature #{} did not start within {:?}", index + 1, options.startup_timeout))
            })??;
        }
        if let Some(mock) = &self.0.mock_server {
            for file in &options.mock_server_files {
                mock.load_expectations(&json::file(file).resolve(&self.new_variables())?).await?;
            }
        }

        let mut waits: Vec<_> = self.0.services.values().map(|url| self.wait_healthy(url)).collect();
        if let Some(readiness) = &options.readiness {
            waits.push(Box::pin(eventually(options.startup_timeout, "service ready (readiness check)", || {
                (readiness.0)(self.clone())
            })));
        } else if options.serves_http {
            waits.push(self.wait_healthy(&self.0.base_url));
        }
        try_join_all(waits).await?;
        println!("[scenarify] ready in {:.1}s", started.elapsed().as_secs_f64());
        Ok(())
    }

    fn wait_healthy<'a>(&'a self, base: &'a Url) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = join(base, &self.0.options.health_path)?;
            eventually(self.0.options.startup_timeout, &format!("service at {base} healthy"), || async {
                let status = self.0.http.get(url.clone()).send().await?.status();
                if status.is_success() { Ok(()) } else { Err(Error::new(format!("health returned {status}"))) }
            })
            .await
        })
    }

    /// Stops the features, last one first. Nothing calls this for you.
    pub async fn stop(&self) {
        for feature in self.0.options.features.iter().rev() {
            feature.stop().await;
        }
    }

    /// A new scenario with fresh ids.
    pub fn scenario(&self) -> Scenario {
        Scenario::new(self.clone())
    }

    /// Fresh variables: this fixture's brand, a new customer id and a new guid.
    #[must_use]
    pub fn new_variables(&self) -> Variables {
        let customer = Uuid::new_v4().to_string();
        if self.0.options.unique_brand_per_scenario {
            Variables::new(&format!("{}-{}", self.0.brand, Uuid::new_v4().simple()), &customer)
        } else {
            Variables::new(&self.0.brand, &customer)
        }
    }

    /// The options it was built with.
    #[must_use]
    pub fn options(&self) -> &FixtureOptions {
        &self.0.options
    }

    /// The merged settings.
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.0.config
    }

    /// The service's base URL, ending in `/`.
    #[must_use]
    pub fn base_url(&self) -> &str {
        self.0.base_url.as_str()
    }

    /// The base URL of a service named in the options.
    ///
    /// # Errors
    /// When there is no such service.
    pub fn service_url(&self, name: &str) -> Result<&str> {
        self.service(Some(name)).map(Url::as_str)
    }

    /// A plain HTTP client, for calls a step cannot make. Use it inside a step or [`block_on`](crate::block_on), so that
    /// its connections outlive the test.
    #[must_use]
    pub fn http(&self) -> &Client {
        &self.0.http
    }

    /// The MockServer client.
    ///
    /// # Errors
    /// When the options do not turn it on.
    pub fn mock_server(&self) -> Result<&MockServer> {
        self.0.mock_server.as_ref().ok_or_else(|| Error::new("MockServer is not enabled: set FixtureOptions::mock_server."))
    }

    /// The feature of this type.
    ///
    /// # Errors
    /// When the options do not list one.
    pub fn feature<T: FixtureFeature>(&self) -> Result<&T> {
        self.0.options.features.iter().find_map(|feature| (&**feature as &dyn Any).downcast_ref()).ok_or_else(|| {
            Error::new(format!("{} is not configured: add it to FixtureOptions::features.", std::any::type_name::<T>()))
        })
    }

    /// Runs a setup once for the whole fixture, whichever test asks first, and gives everyone its result. A failure is
    /// kept too.
    ///
    /// # Errors
    /// When the setup failed, or the key was first used with another type.
    pub async fn ensure_once<T, F>(&self, key: &str, setup: impl FnOnce() -> F) -> Result<T>
    where
        T: Clone + Send + Sync + 'static,
        F: Future<Output = Result<T>>,
    {
        let cell = self.0.once.lock().unwrap_or_else(PoisonError::into_inner).entry(key.to_owned()).or_default().clone();
        let run = || async { catch(setup()).await.map(|value| Arc::new(value) as Arc<dyn Any + Send + Sync>) };
        let value = cell.get_or_init(run).await.clone()?;
        value.downcast_ref::<T>().cloned().ok_or_else(|| Error::new(format!("'{key}' was first set up with another type")))
    }

    fn service(&self, name: Option<&str>) -> Result<&Url> {
        let Some(name) = name else {
            return Ok(&self.0.base_url);
        };
        let missing = || Error::new(format!("Service '{name}' is not configured: add it to FixtureOptions::services."));
        self.0.services.get(name).ok_or_else(missing)
    }

    pub(crate) fn request(&self, service: Option<&str>, method: Method, path: &str, identity: &Identity) -> Result<Request> {
        let mut request = Request::new(method, join(self.service(service)?, path)?);
        let headers = request.headers_mut();
        headers.clone_from(&self.0.default_headers);
        if self.0.options.send_identity_headers {
            for (name, value) in [("auth-claim-scopes", &identity.scopes), ("userId", &identity.user), ("brand", &identity.brand)]
            {
                if !value.is_empty() {
                    insert_header(headers, name, value)?;
                }
            }
        }
        insert_header(headers, "Request-Id", &Uuid::new_v4().simple().to_string())?;
        Ok(request)
    }
}

fn insert_header(headers: &mut HeaderMap, name: &str, value: &str) -> Result<()> {
    let invalid = |e: &dyn std::fmt::Display| Error::new(format!("header '{name}': {e}"));
    headers.insert(HeaderName::try_from(name).map_err(|e| invalid(&e))?, HeaderValue::from_str(value).map_err(|e| invalid(&e))?);
    Ok(())
}

fn base_url(key: &str, text: &str) -> Result<Url> {
    let url = format!("{}/", text.trim_end_matches('/'));
    Url::parse(&url).map_err(|e| Error::new(format!("the setting '{key}' is not a URL ('{text}'): {e}")))
}

/// Appends as text: `Url::join` would read a path such as `a:b` as a URL of its own.
pub(crate) fn join(base: &Url, path: &str) -> Result<Url> {
    let url = format!("{base}{}", path.trim_start_matches('/'));
    Url::parse(&url).map_err(|e| Error::new(format!("'{url}' is not a URL: {e}")))
}
