//! The reply read while the user's rules run, offline: on where the running rules include the
//! reply's script and it holds the reply on, else as its own flag says.

use std::sync::Arc;

use engine_provider::Vacation;
use serde_json::{Value, json};

use super::tests::{WITH, WITHOUT, over, rules_running, session};
use crate::{
    JmapProvider,
    provider::provider_test_support::{FakeExecutor, account},
};

#[tokio::test]
async fn a_reply_the_running_rules_include_reads_as_on_though_its_flag_says_off() {
    let doc = |listing: Value| {
        json!({ "methodResponses": [
            ["VacationResponse/get", { "accountId": "e", "state": "steaq", "list": [{
                "id": "singleton", "isEnabled": false, "fromDate": null, "toDate": null,
                "subject": "Away", "textBody": "Away.", "htmlBody": null
            }], "notFound": [] }, "0"],
            ["SieveScript/get", listing["methodResponses"][0][1].clone(), "1"]
        ] })
    };
    let (provider, _) = over(vec![doc(rules_running())], WITH);
    assert!(provider.read_vacation(&account()).await.unwrap().enabled);
    let (provider, _) = over(vec![doc(rules_running())], WITHOUT);
    assert!(!provider.read_vacation(&account()).await.unwrap().enabled);
    // From Stalwart 1.2 the reply's script is `managed`, and holds a reply switched off under
    // `if false`: included, it runs nothing of it.
    let mut managed = rules_running();
    managed["methodResponses"][0][1]["list"][0]["name"] = json!("managed");
    let reply_blob = managed["methodResponses"][0][1]["list"][0]["blobId"]
        .as_str()
        .unwrap()
        .to_owned();
    let included = WITH.replace("\"vacation\"", "\"managed\"");
    for (reply, on) in [(MANAGED_ON, true), (MANAGED_OFF, false)] {
        let exec = Arc::new(
            FakeExecutor::from_session(&session(), vec![doc(managed.clone())])
                .with_download_body(included.as_bytes())
                .with_blob_body(&reply_blob, reply.as_bytes()),
        );
        let provider = JmapProvider::with_executor(Box::new(exec));
        assert_eq!(
            provider.read_vacation(&account()).await.unwrap().enabled,
            on
        );
    }
}

/// Stalwart's `managed` script (from 1.2) holding the reply alone, switched on and off.
const MANAGED_ON: &str =
    include_str!("../../engine-sieve/tests/fixtures/stalwart/managed_none.sieve");
const MANAGED_OFF: &str =
    include_str!("../../engine-sieve/tests/fixtures/stalwart/managed_none_off.sieve");

#[tokio::test]
async fn a_read_falls_back_to_the_flag_where_the_rules_cannot_be_read_and_follows_the_include() {
    let doc = |state: &str| {
        json!({ "methodResponses": [
            ["VacationResponse/get", { "accountId": "e", "state": state, "list": [{
                "id": "singleton", "isEnabled": false, "fromDate": null, "toDate": null,
                "subject": "Away", "textBody": "Away.", "htmlBody": null
            }], "notFound": [] }, "0"],
            ["SieveScript/get", rules_running()["methodResponses"][0][1].clone(), "1"]
        ] })
    };
    // B4: the running script's blob cannot be downloaded.
    let exec = Arc::new(FakeExecutor::from_session(&session(), vec![doc("steaq")]));
    let provider = JmapProvider::with_executor(Box::new(exec));
    assert!(!provider.read_vacation(&account()).await.unwrap().enabled);
    // Nor decoded.
    let exec = Arc::new(
        FakeExecutor::from_session(&session(), vec![doc("steaq")]).with_download_body(b"\xff"),
    );
    let provider = JmapProvider::with_executor(Box::new(exec));
    assert!(!provider.read_vacation(&account()).await.unwrap().enabled);
    // The include is there and the reply's state is not the scripts': the server still runs the
    // reply through it at delivery, so it reads as on.
    let (provider, _) = over(vec![doc("elsewhere")], WITH);
    assert!(provider.read_vacation(&account()).await.unwrap().enabled);
}
