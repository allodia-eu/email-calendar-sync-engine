//! Gated live proof that every entry of a `calendarView/delta` page is read, and to the right
//! time: Graph gives some in the zone `Prefer` asks for and some in UTC (`graph.md`, "Calendar").
//!
//! Near midnight the two name different days, so the probes sit there: a single event at 23:30, a
//! series at 00:30 with one occurrence moved, and an all-day event. None has an attendee.

mod common;

use common::*;
use engine_core::{
    calendar::{Event, Frequency, RecurrenceBound, RecurrenceOverride, RecurrenceRule},
    ids::{CalendarId, Uid},
    sync::SyncUpdate,
    time::CalendarDateTime,
};
use engine_provider::{
    CalendarSync, CalendarWrites, DraftRecurrence, EventDeletion, EventDraft, EventEdit,
    EventPatch, EventWriteReceipt, Occurrence, PatchTarget,
};
use serde_json::Value;

#[tokio::test]
async fn live_every_entry_of_a_delta_page_is_read_at_its_own_time() {
    let Some(token) = token() else {
        eprintln!("skipping live_calendar_entry_forms: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let day = time::OffsetDateTime::now_utc().date() + time::Duration::days(200);
    let provider = Windowed {
        provider: graph_calendars(&token),
        window: days(day - time::Duration::days(2), day + time::Duration::days(6)),
    };
    let listed = provider.sync_calendars(&account(), None).await.unwrap();
    let SyncUpdate::Snapshot { objects, .. } = listed.sync.update else {
        panic!("expected a calendar snapshot");
    };
    let calendar = objects.into_iter().find(|c| c.is_default).unwrap().id;

    let mut created = Vec::new();
    let outcome = probe(&provider, &token, &calendar, day, &mut created).await;
    for receipt in &created {
        let event = base_from(
            &calendar,
            receipt.event.as_str(),
            &receipt.uid,
            engine_core::version::RevisionTokens::none(),
        );
        provider
            .delete_event(&account(), None, &EventDeletion::of(&event))
            .await
            .expect("delete a probe");
    }
    outcome.unwrap();
}

/// Creates the probes, naming each in `created`, and checks what a first pass makes of them.
async fn probe(
    provider: &Windowed,
    token: &str,
    calendar: &CalendarId,
    day: time::Date,
    created: &mut Vec<EventWriteReceipt>,
) -> Result<(), String> {
    let next = day + time::Duration::days(1);
    let late = zoned(&format!("{day}T23:30:00"));
    let early = zoned(&format!("{day}T00:30:00"));
    let whole = CalendarDateTime::Date(day.to_string().parse().unwrap());
    let mut daily = RecurrenceRule::new(Frequency::Daily);
    daily.bound = RecurrenceBound::Count(3.try_into().unwrap());
    let drafts = [
        draft(
            calendar,
            "single",
            &late,
            &zoned(&format!("{next}T00:30:00")),
        ),
        draft(
            calendar,
            "day",
            &whole,
            &CalendarDateTime::Date(next.to_string().parse().unwrap()),
        ),
        draft(
            calendar,
            "series",
            &early,
            &zoned(&format!("{day}T01:00:00")),
        )
        .repeating(DraftRecurrence::new(daily)),
    ];
    for draft in &drafts {
        let receipt = provider.create_event(&account(), draft).await;
        created.push(receipt.map_err(|e| format!("create: {e}"))?);
    }
    let series = &created[2];
    let base = base_from(
        calendar,
        series.event.as_str(),
        &series.uid,
        series.revisions.clone(),
    );
    let moved = EventEdit::new(
        &base,
        PatchTarget::Instance(Occurrence::starting(zoned(&format!("{next}T00:30:00")))),
        EventPatch::new("2027-01-02T10:00:00Z".parse().unwrap())
            .start(zoned(&format!("{next}T00:45:00")))
            .end(zoned(&format!("{next}T01:15:00"))),
    );
    provider
        .patch_event(&account(), &base, &moved)
        .await
        .map_err(|e| format!("move one occurrence: {e}"))?;

    let pass = provider
        .sync_events(&account(), calendar, None)
        .await
        .map_err(|e| format!("sync: {e}"))?;
    let SyncUpdate::Snapshot { objects, .. } = pass.update else {
        return Err("a first pass is a snapshot".to_owned());
    };
    let kept = kept_entries(token, calendar, provider.window).await;
    if objects.len() != kept {
        return Err(format!("{kept} entries listed, {} read", objects.len()));
    }
    let read = |at: usize| -> Result<&Event, String> {
        let event = objects.iter().find(|event| event.id == created[at].event);
        event.ok_or_else(|| format!("probe {at} was not listed"))
    };
    for (at, start) in [late, whole, early].iter().enumerate() {
        if &read(at)?.start != start {
            return Err(format!("probe {at} starts at {:?}", read(at)?.start));
        }
    }
    let overrides = &read(2)?.recurrence.as_ref().ok_or("no rule")?.overrides;
    let key = format!("{next}T00:30:00").parse().unwrap();
    let Some(RecurrenceOverride::Patch(patch)) = overrides.get(&key) else {
        return Err(format!("the moved occurrence is not keyed on {key}"));
    };
    let start = patch.get("start").and_then(Value::as_str);
    if start != Some(format!("{next}T00:45:00").as_str()) {
        return Err(format!("the moved occurrence starts at {start:?}"));
    }
    Ok(())
}

fn draft(
    calendar: &CalendarId,
    name: &str,
    start: &CalendarDateTime,
    end: &CalendarDateTime,
) -> EventDraft {
    EventDraft::new(
        calendar.clone(),
        Uid::new(format!("live-forms-{name}@example.test")).unwrap(),
        "provider-graph live entry-form probe",
        start.clone(),
        end.clone(),
        "2027-01-02T10:00:00Z".parse().unwrap(),
    )
}

/// How many masters and single events Graph lists in the window, over every page.
async fn kept_entries(
    token: &str,
    calendar: &CalendarId,
    window: engine_core::time::Horizon,
) -> usize {
    let http = engine_tls::TlsClientConfig::bundled()
        .reqwest_builder()
        .build()
        .unwrap();
    let mut kept = 0;
    let mut next = Some(format!(
        "https://graph.microsoft.com/v1.0/me/calendars/{}/calendarView/delta?startDateTime={}&endDateTime={}",
        calendar.key().as_str(),
        window.start(),
        window.end()
    ));
    while let Some(url) = next {
        let answer = http.get(url).bearer_auth(token).send().await.unwrap();
        let page: Value = serde_json::from_str(&answer.text().await.unwrap()).unwrap();
        let entries = page["value"].as_array().expect("a page of entries");
        kept += entries
            .iter()
            .filter(|entry| {
                matches!(
                    entry["type"].as_str(),
                    Some("seriesMaster" | "singleInstance")
                )
            })
            .count();
        next = page["@odata.nextLink"].as_str().map(str::to_owned);
    }
    kept
}
