//! One observed EC2 host, not gateway-wide spend or a billing feed.
use super::{AwsHostStatus, widgets::*};
use ratatui::text::Line;

const RATE_ENV: &str = "JCODE_EC2_RATE";

fn rate(
    region: &str,
    kind: &str,
    configured: Option<&std::ffi::OsStr>,
) -> Option<(f64, &'static str)> {
    if let Some(config) = configured {
        let mut fields = config.to_str()?.split(':');
        if fields.next()? != region || fields.next()? != kind {
            return None;
        }
        let Ok(hourly) = fields.next()?.parse::<f64>() else {
            return None;
        };
        return (fields.next().is_none() && hourly > 0.0 && (hourly * 730.0).is_finite())
            .then_some((hourly, "Operator rate (JCODE_EC2_RATE)"));
    }
    // AWS Price List GetProducts: AmazonEC2, Shared, Linux, NA software, Used,
    // OnDemand, Hrs. Snapshot rather than a claim of live or negotiated pricing.
    match (region, kind) {
        ("us-east-1", "t3.small") => {
            Some((0.0208, "AWS Price List · 2026-12-03 · SKU QA3NBPZEQKZ2K9AR"))
        }
        ("us-east-1", "m8a.large") => Some((
            0.12172,
            "AWS Price List · 2026-12-29 · SKU 7XPSPN2NKJZCYEA4",
        )),
        _ => None,
    }
}

/// Partial allocation of the bundled compute rate, never an additional CPU charge.
pub(super) fn allocation<'a>(
    snapshot: &'a super::GatewayStatusSnapshot,
    host: Option<&AwsHostStatus>,
) -> Option<impl Fn(&str) -> f64 + use<'a>> {
    tenant_allocation(
        snapshot.tenant_hardware.as_ref()?,
        host?,
        jcode_env::var_os(RATE_ENV).as_deref(),
    )
}

// Validate the shared host measurements once, not once for every visible row.
fn tenant_allocation<'a>(
    hw: &'a jcode_serverless::gateway::TenantHardwareSnapshot,
    host: &AwsHostStatus,
    configured: Option<&std::ffi::OsStr>,
) -> Option<impl Fn(&str) -> f64 + use<'a>> {
    if hw.turn_cpu_window_secs? == 0
        || host.state != "running"
        || hw.instance_id.as_ref()? != host.instance_id.as_ref()?
    {
        return None;
    }
    let (usd, _) = rate(&host.region, host.instance_type.as_deref()?, configured)?;
    let sum = hw
        .turn_cpu_host_shares
        .values()
        .try_fold(0.0, |s, &v| (0.0..=1.0).contains(&v).then_some(s + v))?;
    if sum > 1.0 + 1e-12 {
        return None;
    }
    Some(move |tenant: &str| {
        usd * hw
            .turn_cpu_host_shares
            .get(tenant)
            .copied()
            .unwrap_or_default()
    })
}

pub(super) fn summary(host: &AwsHostStatus) -> Option<String> {
    host.instance_id.as_ref()?;
    let (usd, _) = rate(
        &host.region,
        host.instance_type.as_deref()?,
        jcode_env::var_os(RATE_ENV).as_deref(),
    )?;
    Some(format!(
        "  ·  Compute estimate ${usd:.5}/running hour (Cost tab)"
    ))
}

pub(super) fn lines(host: Option<&AwsHostStatus>, width: usize) -> Vec<Line<'static>> {
    let mut rows = vec![fit_line(
        vec![bold("EC2 compute estimate · not billed cost", HEADER)],
        width,
    )];
    let mut row = |text: String| rows.push(fit_line(vec![s(text, MUTED)], width));
    if let Some(host) = host
        && let (Some(id), Some(kind)) = (&host.instance_id, &host.instance_type)
    {
        row(format!("{kind} · {} · {} · {id}", host.region, host.state));
        if let Some((hourly, source)) =
            rate(&host.region, kind, jcode_env::var_os(RATE_ENV).as_deref())
        {
            row(format!(
                "${hourly:.5}/h · ${:.2} for 730 running hours",
                hourly * 730.0
            ));
            row(source.into());
            if source.starts_with("AWS") {
                row("Basis: Linux, shared, On-Demand".into());
            }
            row("Excludes storage, networking, credits and taxes.".into());
        } else {
            row("No matching compute rate.".into());
            row(format!("Set {RATE_ENV}={}:{}:<USD/hr>", host.region, kind));
        }
    } else {
        row("Estimate unavailable: no identified EC2 host.".into());
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn price_list_is_scoped_and_projection_is_compute_only() {
        assert_eq!(
            rate("us-east-1", "t3.small", None).unwrap().0 * 730.0,
            15.184
        );
        assert!(rate("us-west-2", "t3.small", None).is_none());
        assert!(rate("us-east-1", "t3.micro", None).is_none());
        assert!(lines(None, 80)[1].to_string().contains("unavailable"));
    }
    #[test]
    fn m8a_large_price_is_regional_and_respects_overrides() {
        let lookup = |config| rate("us-east-1", "m8a.large", config);
        assert_eq!(
            lookup(None),
            Some((
                0.12172,
                "AWS Price List · 2026-12-29 · SKU 7XPSPN2NKJZCYEA4"
            ))
        );
        assert!(rate("us-west-2", "m8a.large", None).is_none());
        assert_eq!(
            lookup(Some("us-east-1:m8a.large:0.10".as_ref())).unwrap().0,
            0.10
        );
        assert!(lookup(Some("us-east-1:t3.small:0.10".as_ref())).is_none());
    }
    #[test]
    fn allocation_needs_matching_running_host_rate_and_bounded_measurements() {
        use jcode_serverless::gateway::TenantHardwareSnapshot;
        let mut host = AwsHostStatus {
            region: "r".into(),
            state: "running".into(),
            instance_id: Some("i-test".into()),
            instance_type: Some("t".into()),
            public_ip: None,
            az: None,
            name: None,
            detail: String::new(),
        };
        let mut hw = TenantHardwareSnapshot {
            instance_id: host.instance_id.clone(),
            turn_cpu_window_secs: Some(10),
            turn_cpu_host_shares: [("a".into(), 0.1), ("b".into(), 0.2)].into(),
            ..Default::default()
        };
        let rate = Some("r:t:2".as_ref());
        assert_eq!(
            tenant_allocation(&hw, &host, rate).map(|f| f("a")),
            Some(0.2)
        );
        assert_eq!(
            tenant_allocation(&hw, &host, rate).map(|f| f("idle")),
            Some(0.)
        );
        assert_eq!(tenant_allocation(&hw, &host, None).map(|f| f("a")), None);
        host.instance_id = Some("different".into());
        assert_eq!(tenant_allocation(&hw, &host, rate).map(|f| f("a")), None);
        host.instance_id = hw.instance_id.clone();
        host.state = "stopped".into();
        assert_eq!(tenant_allocation(&hw, &host, rate).map(|f| f("a")), None);
        host.state = "running".into();
        hw.turn_cpu_host_shares.insert("b".into(), 0.95);
        assert_eq!(tenant_allocation(&hw, &host, rate).map(|f| f("a")), None);
    }
    #[test]
    fn invalid_overrides_never_fall_back_silently() {
        for config in [
            "us-west-2:t3.small:1",
            "us-east-1:m1.large:1",
            "us-east-1:t3.small:NaN",
            "us-east-1:t3.small:-1",
            "us-east-1:t3.small:1e308",
            "us-east-1:t3.small:1:2",
        ] {
            assert!(rate("us-east-1", "t3.small", Some(config.as_ref())).is_none());
        }
        #[cfg(unix)]
        assert!(
            rate(
                "us-east-1",
                "t3.small",
                Some(std::os::unix::ffi::OsStrExt::from_bytes(b"\xff"))
            )
            .is_none()
        );
        assert_eq!(rate("r", "t", Some("r:t:0.25".as_ref())).unwrap().0, 0.25);
    }
}
