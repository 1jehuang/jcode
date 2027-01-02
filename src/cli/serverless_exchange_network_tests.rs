use super::serverless_exchange_network_error;

#[test]
fn timeouts_are_network_errors_but_gateway_answers_are_not() {
    let timeout = anyhow::anyhow!("timed out reaching https://runtime.jcode.sh")
        .context("serverless grant exchange failed");
    assert!(serverless_exchange_network_error(&timeout));
    let denied = anyhow::anyhow!("401 Unauthorized: invalid token")
        .context("serverless grant exchange failed");
    assert!(!serverless_exchange_network_error(&denied));
}
