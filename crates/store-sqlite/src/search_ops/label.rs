//! `label:`: a message carrying any one of the named labels, on whichever axis each lives.

use engine_core::mail::LabelId;

use super::{Filter, Param};

/// The `membership` row a `label:` value names: a [`LabelId`]'s text form names its axis and
/// value; anything else is a mailbox id, which is what `label:` meant before labels had axes.
fn membership_of(value: &str) -> (&'static str, String) {
    match value.parse::<LabelId>() {
        Ok(LabelId::Keyword(keyword)) => ("keyword", keyword.as_str().to_owned()),
        Ok(LabelId::Mailbox(mailbox)) => ("mailbox", mailbox.as_str().to_owned()),
        Ok(LabelId::Category(category)) => ("category", category.as_str().to_owned()),
        Err(_) => ("mailbox", value.to_owned()),
    }
}

/// `EXISTS` on the membership junction for a message (alias `mi`) carrying any of `values`.
pub(super) fn label_filter(filter: &mut Filter, values: &[String]) {
    if values.is_empty() {
        return;
    }
    let either = vec!["(m.kind = ? AND m.value = ?)"; values.len()].join(" OR ");
    let clause = format!(
        "EXISTS (SELECT 1 FROM membership m WHERE m.scope_key = mi.scope_key \
         AND m.provider_key = mi.provider_key AND ({either}))"
    );
    let params = values.iter().flat_map(|value| {
        let (kind, value) = membership_of(value);
        [Param::Text(kind.to_owned()), Param::Text(value)]
    });
    filter.and(&clause, params);
}

#[cfg(test)]
mod tests {
    use super::membership_of;

    #[test]
    fn a_label_value_names_its_axis_or_reads_as_a_mailbox() {
        assert_eq!(
            membership_of("keyword:ToDo"),
            ("keyword", "todo".to_owned())
        );
        assert_eq!(
            membership_of("mailbox:Label_17"),
            ("mailbox", "Label_17".to_owned())
        );
        assert_eq!(
            membership_of("category:Rode categorie"),
            ("category", "Rode categorie".to_owned())
        );
        assert_eq!(membership_of("work"), ("mailbox", "work".to_owned()));
    }
}
