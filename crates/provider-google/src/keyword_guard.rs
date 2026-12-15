//! Refusing a label change that would make, rename or remove a label standing for a registered
//! keyword (`crate::named_labels`). Such a label is read back as the keyword, so one made or
//! renamed to a keyword's name would vanish from the label list, and one renamed or removed
//! would lose the keyword. A rename and a folder delete reach every label beneath the target.

use engine_provider::{ProviderError, ProviderResult};

use crate::{
    labels_write::{Label, subtree},
    named_labels::Labels,
};

fn refused() -> ProviderError {
    ProviderError::invalid_state("that name stands for a keyword")
}

/// Refuses renaming `label` to the whole name `full` when the label, a label beneath it, or a
/// name the rename would give one, is a keyword's.
pub(crate) fn rename(
    all: &[Label],
    names: &Labels,
    label: &Label,
    full: &str,
) -> ProviderResult<()> {
    if names.names().is_empty() {
        return Ok(());
    }
    let old_prefix = format!("{}/", label.name);
    let standing = names.is_keyword_name(full)
        || subtree(all, label).iter().any(|member| {
            names.is_keyword_name(&member.name)
                || member
                    .name
                    .strip_prefix(&old_prefix)
                    .is_some_and(|rest| names.is_keyword_name(&format!("{full}/{rest}")))
        });
    if standing { Err(refused()) } else { Ok(()) }
}

/// Refuses removing `label` and everything beneath it when one of them is a keyword's.
pub(crate) fn remove_tree(all: &[Label], names: &Labels, label: &Label) -> ProviderResult<()> {
    if subtree(all, label)
        .iter()
        .any(|member| names.is_keyword_name(&member.name))
    {
        Err(refused())
    } else {
        Ok(())
    }
}

/// Refuses a change to `label` alone when it is a keyword's.
pub(crate) fn label_alone(names: &Labels, label: &Label) -> ProviderResult<()> {
    if names.is_keyword_name(&label.name) {
        Err(refused())
    } else {
        Ok(())
    }
}

/// Refuses making a label named `name`.
pub(crate) fn name(names: &Labels, name: &str) -> ProviderResult<()> {
    if names.is_keyword_name(name) {
        Err(refused())
    } else {
        Ok(())
    }
}
