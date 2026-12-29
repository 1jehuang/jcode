//! Coverage for capability-gated event mapping: compaction reports
//! (capability => `compaction_update` pair, missing capability => extended
//! profile text downgrade) and memory-injection notices versus the plain
//! message-chunk fallback.

use super::*;

fn compaction_event(trigger: &str) -> ServerEvent {
    ServerEvent::Compaction {
        trigger: trigger.to_string(),
        pre_tokens: Some(120_000),
        post_tokens: Some(20_000),
        tokens_saved: Some(100_000),
        duration_ms: Some(3_000),
        messages_dropped: None,
        messages_compacted: Some(48),
        summary_chars: Some(2_400),
        active_messages: Some(6),
    }
}

fn mapper(profile: AcpProfile, compaction_enabled: bool) -> EventMapper {
    let mut mapper = EventMapper::new("s1".to_string(), profile, false, false, false, false);
    mapper.reconfigure(profile, false, false, compaction_enabled, false);
    mapper
}

/// Clients without `session.compaction` on the extended profile get the
/// compaction report downgraded to plain conversation text
/// (event_mapper.rs:89-91, :433-440), never a `compaction_update`.
#[test]
fn compaction_without_capability_becomes_extended_profile_text() {
    let mut mapper = mapper(AcpProfile::Extended, false);
    assert!(mapper.compaction_becomes_text());

    let updates = mapper.map_event(compaction_event("background"));

    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0]["sessionUpdate"], "agent_message_chunk");
    assert_eq!(
        updates[0]["content"]["text"],
        "\n[Jcode compacted context: background]\n"
    );
    assert!(
        updates[0].get("compactionId").is_none(),
        "no compaction id may leak to a client without the capability: {updates:?}"
    );
}

/// Without the capability and on the standard profile, the compaction report
/// is dropped entirely: no text, no update (event_mapper.rs:440).
#[test]
fn compaction_without_capability_is_silent_on_standard_profile() {
    let mut mapper = mapper(AcpProfile::Standard, false);
    assert!(!mapper.compaction_becomes_text());

    let updates = mapper.map_event(compaction_event("auto_recovery"));

    assert!(updates.is_empty(), "{updates:?}");
}

/// A client with `session.compaction` gets the ACP compaction timeline: one
/// in-progress update and one completed update sharing a stable id
/// (event_mapper.rs:442-456).
#[test]
fn compaction_with_capability_emits_in_progress_then_completed_updates() {
    let mut mapper = mapper(AcpProfile::Extended, true);

    let updates = mapper.map_event(compaction_event("hard_compact"));

    assert_eq!(updates.len(), 2, "{updates:?}");
    assert_eq!(updates[0]["sessionUpdate"], "compaction_update");
    assert_eq!(updates[0]["status"], "in_progress");
    assert_eq!(updates[1]["sessionUpdate"], "compaction_update");
    assert_eq!(updates[1]["status"], "completed");
    assert_eq!(
        updates[0]["compactionId"], updates[1]["compactionId"],
        "both phases must share one id: {updates:?}"
    );
    let compaction_id = updates[0]["compactionId"].as_str().expect("id string");
    assert!(
        compaction_id.starts_with("jcode-compaction-s1-1"),
        "unexpected id: {compaction_id}"
    );
    assert_eq!(
        updates[1]["summary"][0]["text"],
        "Context compacted (hard_compact)."
    );
}

/// Consecutive compactions get distinct sequential ids so the client can
/// address each timeline entry (event_mapper.rs:442-444).
#[test]
fn consecutive_compactions_get_distinct_ids() {
    let mut mapper = mapper(AcpProfile::Standard, true);

    let first = mapper.map_event(compaction_event("background"));
    let second = mapper.map_event(compaction_event("background"));

    assert_ne!(
        first[0]["compactionId"], second[0]["compactionId"],
        "each compaction needs a fresh id"
    );
}

/// `run_prompt` builds a fresh mapper per turn and the idle drain keeps its
/// own; the compaction sequence must live in the session-shared activity
/// state so ids stay unique across those mappers instead of restarting at 1
/// and overwriting earlier timeline entries.
#[test]
fn compaction_ids_stay_unique_across_fresh_mappers_sharing_activity() {
    let activity = Arc::new(std::sync::Mutex::new(SessionActivity::default()));
    let mut first = mapper(AcpProfile::Standard, true)
        .with_activity(Arc::clone(&activity));
    let mut second = mapper(AcpProfile::Standard, true).with_activity(activity);

    let first_id = first.map_event(compaction_event("background"))[0]["compactionId"].clone();
    let second_id = second.map_event(compaction_event("auto"))[0]["compactionId"].clone();

    assert_ne!(
        first_id, second_id,
        "a fresh mapper must not restart the compaction sequence"
    );
    assert_eq!(
        second_id, "jcode-compaction-s1-2",
        "the shared sequence continues where the previous mapper left off"
    );
}

fn memory_injected_event() -> ServerEvent {
    ServerEvent::MemoryInjected {
        count: 3,
        prompt: "memory contents".to_string(),
        display_prompt: Some("display form".to_string()),
        prompt_chars: 512,
        computed_age_ms: 1_200,
        entries: Some(vec![crate::protocol::MemoryInjectionEntry {
            id: "mem-1".to_string(),
            scope: "project".to_string(),
        }]),
    }
}

/// A client that advertised `session.notices` gets the memory injection as a
/// structured notice with the `_meta` payload (event_mapper.rs:255-288).
#[test]
fn memory_injected_with_notices_capability_becomes_notice_event() {
    let mut mapper = EventMapper::new(
        "s1".to_string(),
        AcpProfile::Standard,
        true,
        false,
        false,
        false,
    );

    let updates = mapper.map_event(memory_injected_event());

    assert_eq!(updates.len(), 1, "{updates:?}");
    let notice = &updates[0];
    assert_eq!(notice["sessionUpdate"], "notice");
    assert_eq!(notice["severity"], "info");
    assert_eq!(notice["title"], "Memory injected");
    let description = notice["description"].as_str().expect("description");
    assert!(
        description
            .starts_with("3 relevant memories injected into context (512 chars, 1200ms old)"),
        "{description}"
    );
    assert!(
        description.ends_with("display form"),
        "the display prompt must be appended: {description}"
    );
    assert_eq!(notice["_meta"]["com.jcode/memoryInjection"]["count"], 3);
    assert_eq!(
        notice["_meta"]["com.jcode/memoryInjection"]["prompt"],
        "memory contents"
    );
    assert_eq!(
        notice["_meta"]["com.jcode/memoryInjection"]["entries"][0]["id"],
        "mem-1"
    );
}

/// Without the notices capability the injection degrades to a plain agent
/// message chunk (event_mapper.rs:289-293).
#[test]
fn memory_injected_without_notices_capability_falls_back_to_chunk() {
    let mut mapper = EventMapper::new(
        "s1".to_string(),
        AcpProfile::Standard,
        false,
        false,
        false,
        false,
    );

    let updates = mapper.map_event(memory_injected_event());

    assert_eq!(updates.len(), 1, "{updates:?}");
    assert_eq!(updates[0]["sessionUpdate"], "agent_message_chunk");
    assert_eq!(
        updates[0]["content"]["text"],
        "\n[Jcode memory injected: 3 memories, 512 chars]\n"
    );
    assert!(
        updates[0].get("_meta").is_none(),
        "no structured payload for a client without notices: {updates:?}"
    );
}

/// The public construction path wires client capabilities into the mapper:
/// a client that advertised `session.compaction` through `initialize` gets
/// `compaction_update` from a mapper built the way the runtime builds them,
/// without any `reconfigure` call.
#[test]
fn mapper_construction_uses_advertised_compaction_capability() {
    let caps = AcpClientCapabilities::from_initialize_params(&json!({
        "clientCapabilities": {"session": {"compaction": {}}}
    }));
    let mut mapper = EventMapper::new(
        "s1".to_string(),
        AcpProfile::Extended,
        caps.notices,
        caps.subagents,
        caps.compaction,
        caps.plan,
    );
    let updates = mapper.map_event(compaction_event("auto"));
    assert!(
        updates
            .iter()
            .any(|update| update["sessionUpdate"] == "compaction_update"),
        "an advertised compaction capability must gate compaction updates on the public path: {updates:?}"
    );
}

/// A client that never advertised `session.compaction` still gets the
/// extended-profile text downgrade from the same public construction path.
#[test]
fn mapper_construction_without_compaction_capability_downgrades_to_text() {
    let caps = AcpClientCapabilities::from_initialize_params(&json!({}));
    let mut mapper = EventMapper::new(
        "s1".to_string(),
        AcpProfile::Extended,
        caps.notices,
        caps.subagents,
        caps.compaction,
        caps.plan,
    );
    let updates = mapper.map_event(compaction_event("auto"));
    assert!(
        updates
            .iter()
            .any(|update| update["sessionUpdate"] == "agent_message_chunk"),
        "without the capability the extended profile must downgrade to text: {updates:?}"
    );
}
