use anyhow::{Context, Result};

/// Join a wire route only after the original API base has been used to select
/// the provider, credentials and cache namespace. Never infer an API version,
/// change the authority, or append a route inside a query string.
pub(super) fn endpoint_url(api_base: &str, route: &str) -> Result<String> {
    let mut url = reqwest::Url::parse(api_base).context("Invalid OpenAI-compatible API base")?;
    let path = url.path().trim_end_matches('/');
    // Users often paste a complete chat URL or /v1/models. A bare /models
    // can itself be a deployment base, so leave unversioned prefixes alone.
    let base = path
        .strip_suffix("/chat/completions")
        .or_else(|| {
            path.strip_suffix("/models")
                .filter(|base| base.ends_with("/v1"))
        })
        .unwrap_or(path);
    url.set_path(&format!("{base}/{route}"));
    url.set_fragment(None);
    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatible_paths_are_joined_once_without_changing_the_origin_or_version() {
        for path in ["/v1", "/v1/", "/v1/chat/completions/", "/v1/models"] {
            let base = format!("https://example.test/proxy%2Ftenant{path}?rev=1&next=/models/#x");
            for route in ["chat/completions", "models", "models/org/model/endpoints"] {
                assert_eq!(
                    endpoint_url(&base, route).unwrap(),
                    format!("https://example.test/proxy%2Ftenant/v1/{route}?rev=1&next=/models/")
                );
            }
        }
        for base in [
            "https://chat/completions",
            "https://models",
            "https://example.test/models",
            "https://example.test/gateway/chat/completions-beta",
            "http://[::1]:11434/proxy",
        ] {
            assert_eq!(
                endpoint_url(base, "models").unwrap(),
                format!("{base}/models")
            );
        }
        assert_eq!(
            endpoint_url("https://example.test/openai/v1?api-version=1", "responses").unwrap(),
            "https://example.test/openai/v1/responses?api-version=1"
        );
        assert!(endpoint_url("invalid base", "models").is_err());
    }
}
