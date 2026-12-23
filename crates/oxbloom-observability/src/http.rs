//! HTTP helpers shared by the request timer filter and the tracing filter.

use oxbloom_web::HttpMethod;

/// The `method` tag or span field. A custom method token comes from the client and is never
/// a tag value or a field: it is `OTHER`.
pub(crate) fn method_tag(method: &HttpMethod) -> &'static str {
    match method {
        HttpMethod::Get => "GET",
        HttpMethod::Post => "POST",
        HttpMethod::Put => "PUT",
        HttpMethod::Patch => "PATCH",
        HttpMethod::Delete => "DELETE",
        HttpMethod::Head => "HEAD",
        HttpMethod::Options => "OPTIONS",
        HttpMethod::Trace => "TRACE",
        HttpMethod::Connect => "CONNECT",
        HttpMethod::Other(_) => "OTHER",
    }
}

/// The `uri` of a request that matched no route.
pub(crate) const UNMATCHED: &str = "UNMATCHED";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_methods_are_other() {
        assert_eq!(method_tag(&HttpMethod::Other("GET".into())), "OTHER");
        assert_eq!(method_tag(&HttpMethod::Other("brew".into())), "OTHER");
        assert_eq!(method_tag(&HttpMethod::Get), "GET");
    }
}
