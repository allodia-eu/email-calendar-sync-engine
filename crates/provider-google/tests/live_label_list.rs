//! Gated live check of the label list as `MailLabels`: create a coloured label, list it, rename
//! it, recolour it, put it on a probe message, delete it, and see the message still exists
//! (in All Mail). The label is uniquely named (`zz-engine-test-…`) and removed at the end; the
//! probe, sent to the test account itself (`GOOGLE_TEST_ADDRESS`), is deleted too, whatever else
//! failed. Skips unless `GOOGLE_ACCESS_TOKEN` and `GOOGLE_TEST_ADDRESS` are set:
//!
//! ```sh
//! GOOGLE_TEST_ADDRESS=<the account's address> GOOGLE_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/google-oauth/Cargo.toml -- token)" \
//!   cargo test -p provider-google --test live_label_list -- --nocapture --test-threads=1
//! ```

use std::collections::BTreeSet;

use engine_core::{
    ids::{AccountId, MessageIdHeader, ProviderKey},
    mail::{EmailAddress, LabelColour, LabelId},
    sync::SyncUpdate,
};
use engine_provider::{Draft, LabelChange, MailEdit, MailLabels, Provider};
use provider_google::{GmailProvider, GoogleClient};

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
    let (Some(token), Some(address)) = (env("GOOGLE_ACCESS_TOKEN"), env("GOOGLE_TEST_ADDRESS"))
    else {
        eprintln!(
            "skipping live Gmail label list test: GOOGLE_ACCESS_TOKEN or GOOGLE_TEST_ADDRESS unset"
        );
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
    let mut probe: Option<ProviderKey> = None;

    // Everything that can fail runs here, so the label and the probe are removed below either way.
    let outcome: Result<(), String> = async {
        let created = find(&provider, &label).await.ok_or("not listed")?;
        check(
            created.name == name && created.colour == Some(red),
            format!("{created:?}"),
        )?;

        let renamed = format!("zz-engine-test-renamed-{marker}");
        let rename = LabelChange::Rename {
            target: label.clone(),
            name: renamed.clone(),
        };
        apply(&provider, &rename)
            .await
            .map_err(|e| format!("rename: {e}"))?;
        let listed = find(&provider, &label)
            .await
            .ok_or("not listed after rename")?;
        check(listed.name == renamed, format!("{listed:?}"))?;

        for (colour, shown) in [(Some(blue), Some(blue)), (None, None)] {
            let recolour = LabelChange::Recolour {
                target: label.clone(),
                colour,
            };
            apply(&provider, &recolour)
                .await
                .map_err(|e| format!("recolour: {e}"))?;
            let listed = find(&provider, &label)
                .await
                .ok_or("not listed after recolour")?;
            check(listed.colour == shown, format!("{listed:?}"))?;
        }

        let draft = Draft::new(
            MessageIdHeader::new(format!("label-list-{marker}@example.test")).unwrap(),
            EmailAddress::new(&address),
            vec![EmailAddress::new(&address)],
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
            .map_err(|e| format!("send the probe: {e}"))?
            .email_key;
        probe = Some(key.clone());
        let add = [label.clone()].into_iter().collect();
        for edit in MailEdit::set_labels(&key, &add, &BTreeSet::default()) {
            provider
                .edit_mail(&account(), &edit)
                .await
                .map_err(|e| format!("apply: {e}"))?;
        }
        apply(
            &provider,
            &LabelChange::Delete {
                target: label.clone(),
            },
        )
        .await
        .map_err(|e| format!("delete: {e}"))?;
        check(
            find(&provider, &label).await.is_none(),
            "still listed".into(),
        )?;

        // The probe is still in the account, now only in All Mail.
        let SyncUpdate::Delta { changed, .. } = provider
            .sync_email(&account(), None)
            .await
            .map_err(|e| format!("sync: {e}"))?
            .update
        else {
            return Err("a cursorless sync is an additive backfill".into());
        };
        let survivor = changed.iter().find(|m| m.id.key() == &key);
        let survivor = survivor.ok_or("the message outlives its label")?;
        check(
            survivor.mailboxes.iter().all(|m| m.as_str() != "TRASH"),
            format!("{:?}", survivor.mailboxes),
        )
    }
    .await;

    if let Some(key) = probe
        && let Err(err) = provider.edit_mail(&account(), &MailEdit::delete(key)).await
    {
        eprintln!("cleanup delete gave up (leaving the probe): {err}");
    }
    // Idempotent: also removes the label when a step above failed before the delete.
    let again = provider
        .change_label(&account(), &LabelChange::Delete { target: label })
        .await;

    outcome.expect("the label's life");
    again.expect("a second delete is done");
}

async fn apply(
    provider: &GmailProvider,
    change: &LabelChange,
) -> engine_provider::ProviderResult<engine_provider::LabelReceipt> {
    provider.change_label(&account(), change).await
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn check(ok: bool, detail: String) -> Result<(), String> {
    if ok { Ok(()) } else { Err(detail) }
}
