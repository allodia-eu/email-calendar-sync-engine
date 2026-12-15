//! Gated live check that a label under a registered keyword's name is not listed as a label.
//! A label is made through an adapter with no keyword names, so it is listed; an adapter that
//! registers its name as a keyword leaves it out of the list and refuses to change it. The label
//! is uniquely named (`zz-engine-test-…`) and removed at the end. Skips unless
//! `GOOGLE_ACCESS_TOKEN` is set:
//!
//! ```sh
//! GOOGLE_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/google-oauth/Cargo.toml -- token)" \
//!   cargo test -p provider-google --test live_label_keyword -- --nocapture --test-threads=1
//! ```

use engine_core::{
    ids::AccountId,
    mail::{Keyword, LabelId},
};
use engine_provider::{KeywordName, LabelChange, MailLabels};
use provider_google::{GmailProvider, GoogleClient};

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn connect(token: &str) -> GmailProvider {
    let client = GoogleClient::connect(
        token.to_owned(),
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    GmailProvider::new(client)
}

async fn listed(provider: &GmailProvider, id: &LabelId) -> Result<bool, String> {
    let labels = provider
        .list_labels(&account())
        .await
        .map_err(|e| format!("list: {e}"))?;
    Ok(labels.iter().any(|label| &label.id == id))
}

#[tokio::test]
async fn a_label_under_a_keywords_name_is_not_listed() {
    let Some(token) = std::env::var("GOOGLE_ACCESS_TOKEN")
        .ok()
        .filter(|v| !v.is_empty())
    else {
        eprintln!("skipping live Gmail keyword label test: GOOGLE_ACCESS_TOKEN unset");
        return;
    };
    let plain = connect(&token);
    let marker = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("zz-engine-test-keyword-{marker}");
    let label = plain
        .change_label(
            &account(),
            &LabelChange::Create {
                name: name.clone(),
                colour: None,
            },
        )
        .await
        .expect("create")
        .label
        .expect("a create names its label");

    let outcome: Result<(), String> = async {
        if !listed(&plain, &label).await? {
            return Err("an unregistered name is a label".to_owned());
        }
        let keyword = KeywordName::new(Keyword::new("engine-test").unwrap(), name.to_uppercase())
            .ok_or("a name")?;
        let named = connect(&token).with_keyword_names(vec![keyword]);
        if listed(&named, &label).await? {
            return Err("a registered name is still listed".to_owned());
        }
        let rename = LabelChange::Rename {
            target: label.clone(),
            name: format!("{name}-renamed"),
        };
        if named.change_label(&account(), &rename).await.is_ok() {
            return Err("a rename of the keyword's label was taken".to_owned());
        }
        Ok(())
    }
    .await;

    let removed = plain
        .change_label(&account(), &LabelChange::Delete { target: label })
        .await;
    outcome.expect("the keyword's label");
    removed.expect("the label is deleted");
}
