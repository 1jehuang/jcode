use anyhow::Error;
use reqwest;

pub async fn http_error_body(response: reqwest::Response, context: &str) -> String {
    match response.text().await {
        Ok(body) => body,
        Err(err) => format!("<failed to read {context} response body: {err}>"),
    }
}

pub fn format_error_chain(err: &Error) -> String {
    let mut parts: Vec<String> = err
        .chain()
        .map(|c| c.to_string().trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    parts.dedup();
    match parts.len() {
        0 => "unknown error".to_string(),
        1 => parts.remove(0),
        _ => parts.join(": "),
    }
}
