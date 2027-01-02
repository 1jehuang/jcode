/// Append the swarm sentinels a ladder is missing. The shared constants
/// predate `swarm-deep`, and the client-side ladder advertises both, so the
/// runtime ladder must match or `set_reasoning_effort` rejects what the UI
/// offered.
pub(crate) fn append_swarm_sentinels(mut efforts: Vec<&'static str>) -> Vec<&'static str> {
    for sentinel in jcode_provider_core::reasoning::SWARM_EFFORTS {
        if !efforts.contains(sentinel) {
            efforts.push(sentinel);
        }
    }
    efforts
}
