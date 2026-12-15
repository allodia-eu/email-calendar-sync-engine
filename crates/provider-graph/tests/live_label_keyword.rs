//! Gated live check that a master category under a registered keyword's name is not listed as
//! a label. The entry is made through an adapter with no keyword names, so it is listed; an
//! adapter that registers its name (in another case) leaves it out and refuses to change it. The
//! entry is uniquely named (`zz-engine-test-…`) and removed at the end. Skips unless
//! `GRAPH_ACCESS_TOKEN` of the throwaway account is set:
//!
//! ```sh
//! GRAPH_ACCESS_TOKEN="$(cargo run -q --manifest-path tools/graph-oauth/Cargo.toml -- token)" \
//!   cargo test -p provider-graph --test live_label_keyword -- --nocapture
//! ```

use engine_core::{
    ids::{AccountId, MailboxId},
    mail::{Category, Keyword, LabelId},
};
use engine_provider::{KeywordName, LabelChange, Provider};
use provider_graph::{GraphClient, GraphProvider, MailboxPrincipal};

fn account() -> AccountId {
    AccountId::try_from("live").unwrap()
}

fn provider(token: &str) -> GraphProvider {
    let client = GraphClient::for_mailbox(
        token,
        MailboxPrincipal::Me,
        &engine_tls::TlsClientConfig::bundled(),
        &engine_http::RetryConfig::default(),
        &engine_http::test_server::user_agent(),
    )
    .expect("client");
    GraphProvider::new(client, MailboxId::try_from("inbox").unwrap())
}

async fn listed(provider: &GraphProvider, id: &LabelId) -> Result<bool, String> {
    let labels = provider.mail_labels().ok_or("labels offered")?;
    let all = labels
        .list_labels(&account())
        .await
        .map_err(|e| format!("list: {e}"))?;
    Ok(all.iter().any(|label| &label.id == id))
}

#[tokio::test]
async fn a_master_entry_under_a_keywords_name_is_not_listed() {
    let Some(token) = std::env::var("GRAPH_ACCESS_TOKEN")
        .ok()
        .filter(|v| !v.is_empty())
    else {
        eprintln!("skipping live Graph keyword label test: GRAPH_ACCESS_TOKEN unset");
        return;
    };
    let plain = provider(&token);
    let marker = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name = format!("zz-engine-test-keyword-{marker}");
    let label = LabelId::Category(Category::new(&name).unwrap());
    let labels = plain.mail_labels().expect("offered");
    labels
        .change_label(
            &account(),
            &LabelChange::Create {
                name: name.clone(),
                colour: None,
            },
        )
        .await
        .expect("create");

    let outcome: Result<(), String> = async {
        if !listed(&plain, &label).await? {
            return Err("an unregistered name is a label".to_owned());
        }
        let keyword = KeywordName::new(Keyword::new("engine-test").unwrap(), name.to_uppercase())
            .ok_or("a name")?;
        let named = provider(&token).with_keyword_names(vec![keyword]);
        if listed(&named, &label).await? {
            return Err("a registered name is still listed".to_owned());
        }
        let delete = LabelChange::Delete {
            target: label.clone(),
        };
        let named_labels = named.mail_labels().ok_or("labels offered")?;
        if named_labels.change_label(&account(), &delete).await.is_ok() {
            return Err("a delete of the keyword's entry was taken".to_owned());
        }
        Ok(())
    }
    .await;

    let removed = labels
        .change_label(&account(), &LabelChange::Delete { target: label })
        .await;
    outcome.expect("the keyword's entry");
    removed.expect("the entry is deleted");
}
