use std::fmt;
use std::time::Duration;

pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const DEFAULT_APP_REFERER: &str = "https://github.com/atharva-patill/CLI-Assist";
pub const DEFAULT_APP_TITLE: &str = "cli-assist";
pub const DEFAULT_MAX_ATTEMPTS: usize = 3;

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_RETRY_BASE_DELAY: Duration = Duration::from_millis(250);
const DEFAULT_MAX_RETRY_DELAY: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct OpenAiCompatConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub app_referer: Option<String>,
    pub app_title: Option<String>,
    pub max_attempts: usize,
    pub request_timeout: Duration,
    pub retry_base_delay: Duration,
    pub max_retry_delay: Duration,
}

impl OpenAiCompatConfig {
    pub fn openrouter(api_key: impl Into<String>) -> Self {
        Self {
            api_key: Some(api_key.into()),
            ..Self::default()
        }
    }

    pub fn endpoint_url(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }

    pub(crate) fn effective_max_attempts(&self) -> usize {
        self.max_attempts.max(1)
    }
}

impl Default for OpenAiCompatConfig {
    fn default() -> Self {
        Self {
            base_url: OPENROUTER_BASE_URL.to_string(),
            api_key: None,
            app_referer: Some(DEFAULT_APP_REFERER.to_string()),
            app_title: Some(DEFAULT_APP_TITLE.to_string()),
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            retry_base_delay: DEFAULT_RETRY_BASE_DELAY,
            max_retry_delay: DEFAULT_MAX_RETRY_DELAY,
        }
    }
}

impl fmt::Debug for OpenAiCompatConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let api_key = self.api_key.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("OpenAiCompatConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &api_key)
            .field("app_referer", &self.app_referer)
            .field("app_title", &self.app_title)
            .field("max_attempts", &self.max_attempts)
            .field("request_timeout", &self.request_timeout)
            .field("retry_base_delay", &self.retry_base_delay)
            .field("max_retry_delay", &self.max_retry_delay)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        DEFAULT_APP_REFERER, DEFAULT_APP_TITLE, DEFAULT_MAX_ATTEMPTS, OPENROUTER_BASE_URL,
        OpenAiCompatConfig,
    };

    #[test]
    fn openrouter_constructor_sets_defaults_and_attribution() {
        let config = OpenAiCompatConfig::openrouter("sk-or-secret");

        assert_eq!(config.base_url, OPENROUTER_BASE_URL);
        assert_eq!(config.api_key.as_deref(), Some("sk-or-secret"));
        assert_eq!(config.app_referer.as_deref(), Some(DEFAULT_APP_REFERER));
        assert_eq!(config.app_title.as_deref(), Some(DEFAULT_APP_TITLE));
        assert_eq!(config.max_attempts, DEFAULT_MAX_ATTEMPTS);
        assert_eq!(config.request_timeout, Duration::from_secs(120));
        assert_eq!(config.retry_base_delay, Duration::from_millis(250));
        assert_eq!(config.max_retry_delay, Duration::from_secs(30));
    }

    #[test]
    fn endpoint_url_trims_trailing_slashes_and_appends_chat_completions() {
        let config = OpenAiCompatConfig {
            base_url: "http://127.0.0.1:11434/v1///".to_string(),
            ..OpenAiCompatConfig::default()
        };

        assert_eq!(
            config.endpoint_url(),
            "http://127.0.0.1:11434/v1/chat/completions"
        );
    }

    #[test]
    fn debug_redacts_api_key_when_present_and_preserves_none() {
        let with_key = OpenAiCompatConfig::openrouter("sk-super-secret");
        let rendered = format!("{with_key:?}");
        assert!(!rendered.contains("sk-super-secret"));
        assert!(rendered.contains("Some(\"[REDACTED]\")"));

        let mut without_key = with_key;
        without_key.api_key = None;
        let rendered = format!("{without_key:?}");
        assert!(rendered.contains("api_key: None"));
    }

    #[test]
    fn effective_max_attempts_clamps_zero_to_one() {
        let zero_attempts = OpenAiCompatConfig {
            max_attempts: 0,
            ..OpenAiCompatConfig::default()
        };
        assert_eq!(zero_attempts.effective_max_attempts(), 1);

        let four_attempts = OpenAiCompatConfig {
            max_attempts: 4,
            ..OpenAiCompatConfig::default()
        };
        assert_eq!(four_attempts.effective_max_attempts(), 4);
    }
}
