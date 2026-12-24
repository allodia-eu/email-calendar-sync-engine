//! The parts a scan of a folder reads one at a time, newest first, and checkpoints between.

use crate::sync::uid_set_spec;

/// One part of a scan: one `UID FETCH`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Group {
    /// The sequence set asked for.
    pub(crate) spec: String,
    /// Its lowest UID, below which a scan cut off after it resumes.
    pub(crate) low: u32,
    /// Its highest UID.
    pub(crate) high: u32,
}

/// Descending contiguous UID ranges of `fetch_batch` width covering `1..=high` (`0` = one range).
pub(crate) fn full_range_groups(high: u32, fetch_batch: usize) -> Vec<Group> {
    let step = u32::try_from(fetch_batch)
        .ok()
        .filter(|&step| step > 0)
        .unwrap_or(high);
    let mut groups = Vec::new();
    let mut top = high;
    while top > 0 {
        let low = top.saturating_sub(step - 1).max(1);
        groups.push(Group {
            spec: format!("{low}:{top}"),
            low,
            high: top,
        });
        top = low - 1;
    }
    groups
}

/// Groups a descending UID list into compact sets of `fetch_batch` UIDs each (`0` = one set).
pub(crate) fn list_groups(uids_desc: &[u32], fetch_batch: usize) -> Vec<Group> {
    let step = if fetch_batch == 0 {
        uids_desc.len().max(1)
    } else {
        fetch_batch
    };
    uids_desc
        .chunks(step)
        .filter_map(|chunk| {
            let mut sorted = chunk.to_vec();
            sorted.sort_unstable();
            Some(Group {
                spec: uid_set_spec(&sorted),
                low: *sorted.first()?,
                high: *sorted.last()?,
            })
        })
        .collect()
}
