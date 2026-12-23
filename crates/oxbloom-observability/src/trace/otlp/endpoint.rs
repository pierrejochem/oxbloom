//! The traces URL of an OTLP endpoint setting.

use std::net::IpAddr;

use http::Uri;
use oxbloom_config::ConfigError;

const KEY: &str = "management.tracing.otlp.endpoint";
const SUFFIX: &str = "/v1/traces";

/// The validated URL a batch is posted to.
// The exporter of the next task reads both fields; the settings only validate.
#[allow(dead_code)]
pub(crate) struct TracesUrl {
    /// The endpoint without trailing slashes, followed by `/v1/traces`.
    pub(crate) url: String,
    /// Whether the scheme is `http` and the host is neither `localhost` nor a loopback address.
    pub(crate) plain_remote: bool,
}

fn refuse(message: &str) -> ConfigError {
    ConfigError::invalid(KEY, message)
}

/// Checks `endpoint` and returns the URL `{endpoint}/v1/traces`.
///
/// The text must be an absolute `http` or `https` URL with a host, without userinfo, query or
/// fragment, and must not already end in `/v1/traces`. The checks look at the raw text, so a
/// `?`, a `#` or an `@` in the authority is refused before parsing. No error shows the text.
pub(crate) fn traces_url(endpoint: &str) -> Result<TracesUrl, ConfigError> {
    if endpoint.contains(['?', '#']) {
        return Err(refuse("must not contain a query or a fragment"));
    }
    let authority_start = endpoint.find("://").map_or(0, |at| at + 3);
    let authority = endpoint[authority_start..]
        .split('/')
        .next()
        .unwrap_or_default();
    if authority.contains('@') {
        return Err(refuse("must not contain user information"));
    }
    let uri: Uri = endpoint
        .parse()
        .map_err(|_| refuse("must be an absolute http or https URL with a host"))?;
    let plain = match uri.scheme_str() {
        Some("http") => true,
        Some("https") => false,
        _ => return Err(refuse("must be an absolute http or https URL with a host")),
    };
    let Some(host) = uri.host().filter(|host| !host.is_empty()) else {
        return Err(refuse("must be an absolute http or https URL with a host"));
    };
    let trimmed = endpoint.trim_end_matches('/');
    if trimmed.ends_with(SUFFIX) {
        return Err(refuse("must not end in /v1/traces, which Oxbloom adds"));
    }
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let loopback = bare.eq_ignore_ascii_case("localhost")
        || bare.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
    Ok(TracesUrl {
        url: format!("{trimmed}{SUFFIX}"),
        plain_remote: plain && !loopback,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traces_url_appends_v1_traces_after_trimming_slashes() {
        for endpoint in ["http://h:4318", "http://h:4318//"] {
            assert_eq!(traces_url(endpoint).unwrap().url, "http://h:4318/v1/traces");
        }
        assert_eq!(
            traces_url("https://c.test/otlp/").unwrap().url,
            "https://c.test/otlp/v1/traces"
        );
    }

    #[test]
    fn plain_remote_is_true_only_for_http_to_a_non_loopback_host() {
        for endpoint in [
            "http://localhost",
            "http://127.0.0.1",
            "http://[::1]",
            "https://c.test",
            "https://10.0.0.1",
            "https://localhost",
        ] {
            assert!(!traces_url(endpoint).unwrap().plain_remote, "{endpoint}");
        }
        for endpoint in ["http://c.test", "http://10.0.0.1:4318"] {
            assert!(traces_url(endpoint).unwrap().plain_remote, "{endpoint}");
        }
    }
}
