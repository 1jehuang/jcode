use super::*;

#[test]
fn cloud_overview_reflows_when_memory_rows_arrive_in_short_viewport() {
    use super::super::info_widget_layout::calculate_placements_anchored;
    let now = std::time::SystemTime::now();
    let mut data = InfoWidgetData {
        // A real runtime detail keeps this regression's initial seven-row
        // Overview. Session identity is owned by the status line, not the HUD.
        upstream_provider: Some("fixture-upstream".into()),
        usage_info: Some(UsageInfo {
            provider: UsageProvider::CostBased,
            available: true,
            ..Default::default()
        }),
        cloud_info: Some(CloudStatusInfo {
            host: "cloud-git-fixture".into(),
            remote_dir: "/remote-repo".into(),
            local_dir: Some("/local-repo".into()),
            local_is_source: true,
            started_at: now,
            last_success: Some(now),
            probe_duration_ms: Some(135),
            state: CloudProbeState::Ready,
            machine: None,
            last_transfer_at: None,
            directories: None,
            directories_stale: false,
        }),
        dual_git_info: Some(DualGitInfo::default()),
        ..Default::default()
    };
    // The real 180x55 terminal's startup transcript leaves a 28-row messages
    // viewport. Both cards use its right margin, not the unused screen below.
    let area = Rect::new(0, 0, 180, 28);
    let margins = Margins {
        right_widths: vec![40; 28],
        ..Default::default()
    };
    let initial = calculate_placements_with_cloud_reflow(area, &margins, &data, true, &[], None);
    let before = initial
        .visible
        .iter()
        .find(|p| p.kind == WidgetKind::Overview)
        .unwrap();
    assert_eq!(before.rect.height, 5);
    assert!(
        initial
            .visible
            .iter()
            .any(|p| p.kind == WidgetKind::CloudVm)
    );
    // The tight rail hosts both cloud cards: CloudVm compacts and leaves the
    // rows the pending directories card needs.
    assert!(
        initial
            .visible
            .iter()
            .any(|p| p.kind == WidgetKind::CloudDirectories)
    );
    // The memory counts row arrives asynchronously and grows the Overview
    // by one row.
    data.memory_items = vec![MemoryRow {
        preview: "4".into(),
        scope: MemoryScope::Project,
    }];
    // Reproduce the regression: ordinary anchoring cannot grow into the cloud
    // card above it or past the messages viewport below it.
    let blocked = calculate_placements_anchored(area, &margins, &data, true, &initial.anchors);
    assert_eq!(
        blocked
            .visible
            .iter()
            .find(|p| p.kind == WidgetKind::Overview)
            .unwrap()
            .rect
            .height,
        before.rect.height
    );
    assert!(
        blocked
            .visible
            .iter()
            .any(|p| p.kind == WidgetKind::CloudVm)
    );
    let repaired =
        calculate_placements_with_cloud_reflow(area, &margins, &data, true, &initial.anchors, None);
    let overview = repaired
        .visible
        .iter()
        .find(|p| p.kind == WidgetKind::Overview)
        .unwrap();
    assert!(overview.rect.height > before.rect.height);
    assert_eq!(overview.rect.height, 6);
    let cloud = repaired
        .visible
        .iter()
        .find(|p| p.kind == WidgetKind::CloudVm)
        .unwrap();
    // The repack keeps the cloud rail shared: compact CloudVm beside the
    // directories card, both below the grown Overview.
    assert_eq!(cloud.rect.height, 10);
    assert!(
        repaired
            .visible
            .iter()
            .any(|p| p.kind == WidgetKind::CloudDirectories)
    );
    assert!(overview.rect.intersection(cloud.rect).is_empty());
    let inner = Rect::new(0, 0, overview.rect.width - 2, overview.rect.height - 2);
    let lines = render_sections(&data, inner, now_secs());
    assert_eq!(lines.len(), inner.height as usize);
    let visible = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    for expected in ["4 project", "Cloud: Ready"] {
        assert!(visible.contains(expected), "missing {expected}: {visible}");
    }
    // Once sized, the next frame keeps stable resident positions.
    let stable = calculate_placements_with_cloud_reflow(
        area,
        &margins,
        &data,
        true,
        &repaired.anchors,
        None,
    );
    for p in &repaired.visible {
        assert_eq!(
            stable
                .visible
                .iter()
                .find(|s| s.kind == p.kind)
                .unwrap()
                .rect,
            p.rect
        );
    }
    data.cloud_info = None;
    let ordinary = calculate_placements_anchored(area, &margins, &data, true, &repaired.anchors);
    let local = calculate_placements_with_cloud_reflow(
        area,
        &margins,
        &data,
        true,
        &repaired.anchors,
        None,
    );
    assert_eq!(local.visible.len(), ordinary.visible.len());
    for (actual, expected) in local.visible.iter().zip(&ordinary.visible) {
        assert_eq!(actual.kind, expected.kind);
        assert_eq!(actual.rect, expected.rect);
        assert_eq!(actual.side, expected.side);
    }
    assert!(!local.visible.iter().any(|p| p.kind == WidgetKind::CloudVm));
}
