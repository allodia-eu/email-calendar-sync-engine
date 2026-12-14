//! Every calendar-write intent a host states, and every helper it calls, must be **nameable**
//! through `engine_api`.
//!
//! Nothing here asserts more behaviour than shows the name is the right one. The gate is the
//! compile: `engine-api` re-exports the types a host passes to the facade, and a type left off
//! that list makes the variant that carries it unconstructable — `PatchTarget` was exported while
//! `Occurrence` was not, so `PatchTarget::Instance` could not be built at all, and every
//! behavioural test still passed because none of them named it.
//!
//! So: `use engine_api::…` only. Reaching into `engine_provider` or `engine_core` here
//! would defeat the point.

use engine_api::{
    CalendarAddress, CalendarDateTime, Capabilities, DeleteTarget, DraftRecurrence, Frequency,
    Invitee, InviteePatch, InviteeRole, LocalDateTime, MeetingDraft, Occurrence, OverrideSurvival,
    PatchObject, PatchTarget, Recurrence, RecurrenceEdit, RecurrenceOverride, RecurrenceRule,
    SchedulingIdentity, TimeZoneId, UtcDateTime, WriteGuard,
};

fn wall_clock() -> CalendarDateTime {
    CalendarDateTime::Zoned {
        local: LocalDateTime::new(2026, 8, 24, 9, 0, 0).unwrap(),
        zone: TimeZoneId::iana("Europe/Amsterdam").unwrap(),
    }
}

fn instant() -> UtcDateTime {
    UtcDateTime::new(2026, 8, 24, 7, 0, 0).unwrap()
}

#[test]
fn one_occurrence_can_be_named_for_a_patch() {
    let target = PatchTarget::Instance(Occurrence::at(wall_clock(), instant()));
    assert_ne!(target, PatchTarget::Series);
}

#[test]
fn one_occurrence_can_be_named_for_a_delete() {
    let target = DeleteTarget::Occurrence {
        occurrence: Occurrence::starting(wall_clock()),
        stamp: instant(),
    };
    assert_ne!(target, DeleteTarget::Series);
}

#[test]
fn a_recurrence_can_be_set_and_cleared() {
    let rule = RecurrenceRule::new(Frequency::Weekly);
    let set = RecurrenceEdit::Set(Box::new(DraftRecurrence::ending_at(rule, instant())));
    assert_ne!(set, RecurrenceEdit::Clear);
}

#[test]
fn meeting_intent_can_be_named_through_the_facade() {
    let guest = CalendarAddress::parse("guest@example.test").unwrap();
    let meeting = MeetingDraft::new(
        SchedulingIdentity::new(CalendarAddress::parse("owner@example.test").unwrap()),
        vec![Invitee::required(SchedulingIdentity::new(guest.clone()))],
    );
    meeting.validate(None).unwrap();

    let patch = InviteePatch::new().upsert(Invitee::optional(SchedulingIdentity::new(guest)));
    assert_eq!(patch.upserts()[0].role(), InviteeRole::Optional);
}

#[test]
fn what_a_series_edit_costs_can_be_read_and_named() {
    // A host reads this before offering the edit and words its warning from it, so it has to
    // be able to hold the answer — not just call the method and match inline.
    let caps = Capabilities::none().with_calendar_writes(WriteGuard::Enforced, GOOGLE_SHAPED);
    let survival: OverrideSurvival = caps.override_survival().expect("stated with the writes");
    assert!(survival.warns_on_series_edit());
    assert_ne!(survival, OverrideSurvival::kept());
}

/// The survival answer of the one transport that overwrites an override's own fields.
const GOOGLE_SHAPED: OverrideSurvival = OverrideSurvival {
    survives_time_change: false,
    survives_rule_change: true,
    clobbers_own_fields: true,
};

#[test]
fn what_one_occurrence_changed_can_be_read_off_the_series() {
    // `RecurrenceOverride::Patch` is exported; without `PatchObject` a host could match the
    // variant and then not name what it was holding.
    let patch: PatchObject =
        PatchObject::new(vec![("title".to_owned(), "Moved".into())]).expect("a well-formed patch");
    let mut recurrence = Recurrence::default();
    recurrence.overrides.insert(
        LocalDateTime::new(2026, 8, 24, 9, 0, 0).unwrap(),
        RecurrenceOverride::Patch(patch),
    );

    let stored = recurrence.overrides.values().next().expect("one override");
    let RecurrenceOverride::Patch(patch) = stored else {
        panic!("expected a patch");
    };
    assert_eq!(patch.get("title").and_then(|v| v.as_str()), Some("Moved"));
}

#[test]
fn an_html_only_reply_can_be_shown_as_text_through_the_facade() {
    let reply = engine_api::AutoReply::default()
        .with_html("<p>Away until Monday.</p><p>For urgent matters, call the office.</p>");
    let text = engine_api::html_to_text(reply.html.as_deref().unwrap());
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines,
        ["Away until Monday.", "For urgent matters, call the office."]
    );
}

#[test]
fn an_out_of_office_reply_s_html_can_be_made_inert_without_pictures_through_the_facade() {
    let reply = engine_api::AutoReply::default().with_html(
        "<p style=\"background: url(https://example.com/bg.png); color: red\">Away\
         <img src=\"data:image/png;base64,iVBORw0KGgo=\"> until Monday.</p><script>x()</script>",
    );
    assert_eq!(
        engine_api::sanitize_inert_without_media(reply.html.as_deref().unwrap()),
        "<p style=\"color: red\">Away until Monday.</p>"
    );
}

#[test]
fn a_label_change_can_be_built_and_read_through_the_facade() {
    use engine_api::{Category, LabelId, LabelMailboxes, MailEdit, MailboxKind, ProviderKey};

    let label: LabelId = "category:Blue".parse().unwrap();
    assert_eq!(label, LabelId::Category(Category::new("Blue").unwrap()));
    let edits = MailEdit::set_labels(
        &ProviderKey::new("m1").unwrap(),
        &[label].into_iter().collect(),
        &std::collections::BTreeSet::new(),
    );
    assert_eq!(edits.len(), 1);
    assert_eq!(MailboxKind::default(), MailboxKind::Folder);
    assert_eq!(
        LabelMailboxes::default().labels_of([], [], []),
        Vec::<LabelId>::new()
    );
}

#[test]
fn an_accounts_labels_can_be_built_and_changed_through_the_facade() {
    use engine_api::{
        Label, LabelAxis, LabelChange, LabelColour, LabelColours, LabelId, LabelReceipt,
        LabelRename, LabelSupport, MailLabels, Rgb, RgbError, keyword_for_label,
    };

    fn takes_a_capability(_: Option<&dyn MailLabels>) {}
    takes_a_capability(None);

    let background: Rgb = "#e74856".parse().unwrap();
    assert!(
        "e74856"
            .parse::<Rgb>()
            .is_err_and(|err: RgbError| err.to_string().contains("e74856"))
    );
    let colour = LabelColour::new(background);
    let keyword = keyword_for_label("Klanten 2026").unwrap();
    let id = LabelId::Keyword(keyword);
    let label = Label::new(id.clone(), "Klanten 2026").with_colour(Some(colour));
    assert_eq!(label.id, id);

    let support = LabelSupport::listed(LabelAxis::Keyword, LabelRename::OnDevice, vec![colour]);
    assert_eq!(support.colours, LabelColours::Palette(vec![colour]));
    let change = LabelChange::Delete { target: id };
    assert!(change.check(&support).is_ok());
    assert_eq!(LabelReceipt::new(None).label, None);
}
