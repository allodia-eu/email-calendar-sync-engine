//! Gated live check of the label list as `MailLabels`: create a coloured label, list it, rename
//! it, recolour it, put it on a probe message, delete it, and see the message still exists
//! (in All Mail). The label is uniquely named (`zz-engine-test-…`) and removed at the end; the
//! probe, sent to the test account itself, is deleted too. Skips unless `GOOGLE_ACCESS_TOKEN`:
//!
//! ```sh
//! GOOGLE_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/google-oauth/Cargo.toml -- token)" \
//!   cargo test -p provider-google --test live_label_list -- --nocapture --test-threads=1
//! ```

use engine_core::{
    ids::{AccountId, MessageIdHeader},
    mail::{EmailAddress, LabelColour, LabelId},
    sync::SyncUpdate,
};
use engine_provider::{Draft, LabelChange, MailEdit, MailLabels, Provider};
use provider_google::{GmailProvider, GoogleClient};

const SELF_ADDRESS: &str = "allodia.e2e@gmail.com";

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn colour(background: &str, text: &str) -> LabelColour {
    LabelColour::new(background.parse().unwrap()).with_text(text.parse().unwrap())
}

async fn find(provider: &GmailProvider, id: &LabelId) -> Option<engine_core::mail::Label> {
    let labels = provider.list_labels(&account()).await.expect("list");
    labels.into_iter().find(|label| &label.id == id)
}

#[tokio::test]
async fn a_label_is_created_listed_changed_and_deleted_and_its_mail_stays() {
    let Some(token) = std::env::var("GOOGLE_ACCESS_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
    else {
        eprintln!("skipping live Gmail label list test: GOOGLE_ACCESS_TOKEN unset");
        return;
    };
    let client = GoogleClient::connect(
        token,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    let provider = GmailProvider::new(client);
    let marker = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("zz-engine-test-{marker}");
    let renamed = format!("zz-engine-test-renamed-{marker}");
    let red = colour("#cc3a21", "#ffffff");
    let blue = colour("#285bac", "#ffffff");

    let label = provider
        .change_label(
            &account(),
            &LabelChange::Create {
                name: name.clone(),
                colour: Some(red),
            },
        )
        .await
        .expect("create")
        .label
        .expect("a create names its label");
    let created = find(&provider, &label).await;

    let rename = provider
        .change_label(
            &account(),
            &LabelChange::Rename {
                target: label.clone(),
                name: renamed.clone(),
            },
        )
        .await;
    let after_rename = find(&provider, &label).await;
    let recolour = provider
        .change_label(
            &account(),
            &LabelChange::Recolour {
                target: label.clone(),
                colour: Some(blue),
            },
        )
        .await;
    let after_recolour = find(&provider, &label).await;
    let clear = provider
        .change_label(
            &account(),
            &LabelChange::Recolour {
                target: label.clone(),
                colour: None,
            },
        )
        .await;
    let after_clear = find(&provider, &label).await;

    let draft = Draft::new(
        MessageIdHeader::new(format!("label-list-{marker}@example.test")).unwrap(),
        EmailAddress::new(SELF_ADDRESS),
        vec![EmailAddress::new(SELF_ADDRESS)],
        format!("Live label list probe {marker}"),
        "Label list probe body.",
    );
    let key = provider
        .submit_email(
            &account(),
            &draft,
            &engine_provider::HandOver::new(&engine_provider::Unrecorded),
        )
        .await
        .expect("send the probe")
        .email_key;
    let add = [label.clone()].into_iter().collect();
    for edit in MailEdit::set_labels(&key, &add, &std::collections::BTreeSet::default()) {
        provider.edit_mail(&account(), &edit).await.expect("apply");
    }
    let deleted = provider
        .change_label(
            &account(),
            &LabelChange::Delete {
                target: label.clone(),
            },
        )
        .await;
    let gone = find(&provider, &label).await;
    // The probe is still in the account, now only in All Mail.
    let SyncUpdate::Delta { changed, .. } = provider
        .sync_email(&account(), None)
        .await
        .expect("sync")
        .update
    else {
        panic!("a cursorless sync is an additive backfill");
    };
    let survivor = changed.iter().find(|m| m.id.key() == &key).cloned();

    if let Err(err) = provider.edit_mail(&account(), &MailEdit::delete(key)).await {
        eprintln!("cleanup delete gave up (leaving the probe): {err}");
    }
    // Idempotent, and a cleanup if an earlier step failed.
    let again = provider
        .change_label(&account(), &LabelChange::Delete { target: label })
        .await;

    let created = created.expect("listed after create");
    assert_eq!(created.name, name);
    assert_eq!(created.colour, Some(red));
    rename.expect("rename");
    assert_eq!(after_rename.expect("listed").name, renamed);
    recolour.expect("recolour");
    assert_eq!(after_recolour.expect("listed").colour, Some(blue));
    clear.expect("clear the colour");
    assert_eq!(after_clear.expect("listed").colour, None);
    deleted.expect("delete");
    assert!(gone.is_none(), "the label is gone from the list");
    let survivor = survivor.expect("the message outlives its label");
    assert!(
        survivor.mailboxes.iter().all(|m| m.as_str() != "TRASH"),
        "{:?}",
        survivor.mailboxes
    );
    again.expect("a second delete is done");
}
