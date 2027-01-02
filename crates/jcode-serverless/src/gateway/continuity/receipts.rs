//! Disk compatibility for the exact receipt chain. An older gateway accepts
//! at most 32 entries and ignores unknown fields on an entry. Keep its array
//! intact, putting overflow *inside* that same gateway-reserved field. A
//! rollback can drop the extension on rewrite, never misalign the last 32 or
//! promote an ordinary upload to a receipt. No prompt or reply is duplicated.
use super::{Commit, LEGACY_WINDOW};
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub(crate) fn serialize<S: Serializer>(
    commits: &[Commit],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct First<'a> {
        #[serde(flatten)]
        current: &'a Commit,
        earlier: &'a [Commit],
    }
    if commits.len() <= LEGACY_WINDOW {
        return commits.serialize(serializer);
    }
    let (earlier, tail) = commits.split_at(commits.len() - LEGACY_WINDOW);
    let mut seq = serializer.serialize_seq(Some(LEGACY_WINDOW))?;
    seq.serialize_element(&First {
        current: &tail[0],
        earlier,
    })?;
    for entry in &tail[1..] {
        seq.serialize_element(entry)?;
    }
    seq.end()
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Commit>, D::Error> {
    #[derive(Deserialize)]
    struct Entry {
        turn_id: String,
        mobile: bool,
        #[serde(default)]
        earlier: Vec<Commit>,
    }
    let mut entries = Vec::<Entry>::deserialize(deserializer)?;
    let Some(first) = entries.first_mut() else {
        return Ok(Vec::new());
    };
    let mut commits = std::mem::take(&mut first.earlier);
    if entries.len() > LEGACY_WINDOW
        || (!commits.is_empty() && entries.len() != LEGACY_WINDOW)
        || entries.iter().any(|e| !e.earlier.is_empty())
    {
        return Err(serde::de::Error::custom("invalid native receipt window"));
    }
    commits.extend(entries.into_iter().map(|entry| Commit {
        turn_id: entry.turn_id,
        mobile: entry.mobile,
    }));
    Ok(commits)
}
