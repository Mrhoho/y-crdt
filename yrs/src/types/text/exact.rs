//! Closed allocation at one gap. In particular, do not call `insert`,
//! `minimize_attr_changes`, or `insert_negated_attributes`: each can advance
//! past old formats and break the origin chain of a multi-run insertion.
use super::*;
use std::collections::BTreeSet;

/// Flat content only: nested shared types have their own allocation/parent rules.
#[derive(Debug, Clone, PartialEq)]
pub enum ExactContent {
    Text(String),
    Embed(Any),
}

/// Attributes describe the complete run, not a patch. Unknown keys are retained.
/// Null is equivalent to absence. An empty Text contributes neither content nor
/// formats; Embed(String) is still an embed, not a text run.
#[derive(Debug, Clone, PartialEq)]
pub struct ExactRun {
    pub content: ExactContent,
    pub attributes: Attrs,
}

/// Counts allocations performed by this call, before commit's ordinary string
/// squashing. For each affected key, its first emitted transition (even if the
/// first affected run is in the middle of the bulk) and its final gap-restoring
/// transition are boundary allocations. Everything else is interior. Thus at
/// most two allocations per affected key are boundary, independent of run count.
/// This is an allocation partition, not a claim that PerRun could reuse every
/// such boundary. All allocations are counted exactly once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BulkInsertWork {
    pub position_walks: u64,
    pub content_items: u64,
    pub interior_format_items: u64,
    pub boundary_format_items: u64,
    pub boundary_keys: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkInsertError {
    IndexOutOfBounds { index: u32, len: u32 },
}
impl std::fmt::Display for BulkInsertError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IndexOutOfBounds { index, len } => {
                write!(f, "bulk insertion index {index} exceeds text length {len}")
            }
        }
    }
}
impl std::error::Error for BulkInsertError {}

pub(super) fn insert_runs<I>(
    branch: BranchPtr,
    txn: &mut TransactionMut,
    index: u32,
    runs: I,
) -> Result<BulkInsertWork, BulkInsertError>
where
    I: IntoIterator<Item = ExactRun>,
{
    if index > branch.content_len {
        return Err(BulkInsertError::IndexOutOfBounds {
            index,
            len: branch.content_len,
        });
    }
    let mut runs = runs
        .into_iter()
        .filter(|run| !matches!(&run.content, ExactContent::Text(text) if text.is_empty()))
        .peekable();
    if runs.peek().is_none() {
        return Ok(BulkInsertWork::default());
    }
    let mut pos = find_position(branch, txn, index).expect("validated position");
    // Match ordinary text insertion's gap association before allocating the
    // first item. Deleted items carry no current attributes. Never advance over
    // a live format, and never advance over an old item after the chain starts.
    while pos.right.as_ref().is_some_and(|item| item.is_deleted()) {
        pos.forward();
    }
    let original = pos.current_attrs.as_deref().cloned().unwrap_or_default();
    let mut work = BulkInsertWork {
        position_walks: 1,
        ..Default::default()
    };
    let mut boundary_keys = BTreeSet::new();
    for mut run in runs {
        // Keep the cursor fixed before the original right neighbour throughout
        // the call. insert_attributes only emits differences in sorted order.
        pos.unset_missing(&mut run.attributes);
        let changed = insert_attributes(branch, txn, &mut pos, run.attributes);
        for key in changed.into_keys() {
            // forward() tracks attributes by &str and allocates a fresh key.
            // Retain the emitted item's Arc instead, so a later closing format
            // shares its opening key just as scalar insert's negated map does.
            if let Some(attrs) = pos.current_attrs.as_mut() {
                if let Some(value) = attrs.remove(&key) {
                    attrs.insert(key.clone(), value);
                }
            }
            if boundary_keys.insert(key) {
                work.boundary_format_items += 1;
            } else {
                work.interior_format_items += 1;
            }
        }
        let item = match run.content {
            ExactContent::Text(text) => {
                txn.create_item(&pos, block::PrelimString(text.into()), None)
            }
            ExactContent::Embed(value) => {
                txn.create_item(&pos, EmbedPrelim::<Any>::Primitive(value), None)
            }
        }
        .expect("nonempty flat content");
        pos.right = Some(item);
        pos.forward();
        work.content_items += 1;
    }
    let mut closing = original;
    pos.unset_missing(&mut closing);
    let changed = insert_attributes(branch, txn, &mut pos, closing);
    work.boundary_format_items += changed.len() as u64;
    boundary_keys.extend(changed.into_keys());
    work.boundary_keys = boundary_keys.len() as u64;
    Ok(work)
}

#[cfg(test)]
mod tests;
