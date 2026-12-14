//! An account's labels through the facade: the stored list, merged with the labels its messages
//! carry, and a change that shows in it when the call returns.

use engine_api::{
    Category, Engine, Label, LabelAxis, LabelChange, LabelColour, LabelId, LabelRename,
    LabelSupport, MailLabels, Rgb,
};
use engine_core::mail::Message;

use super::*;

fn category(name: &str) -> LabelId {
    LabelId::Category(Category::new(name).unwrap())
}

fn keyword(text: &str) -> LabelId {
    LabelId::Keyword(Keyword::new(text).unwrap())
}

fn with(mut message: Message, keywords: &[&str], categories: &[&str]) -> Message {
    message
        .keywords
        .extend(keywords.iter().map(|text| Keyword::new(*text).unwrap()));
    message
        .categories
        .extend(categories.iter().map(|name| Category::new(*name).unwrap()));
    message
}

#[async_trait::async_trait]
impl MailLabels for FakeProvider {
    fn label_support(&self, _account: &AccountId) -> LabelSupport {
        LabelSupport::listed(
            LabelAxis::Category,
            LabelRename::Retag,
            vec![LabelColour::new(Rgb::new(0xe7, 0x48, 0x56))],
        )
    }

    async fn list_labels(&self, _account: &AccountId) -> ProviderResult<Vec<Label>> {
        Ok(self.listed_labels.as_ref().unwrap().lock().unwrap().clone())
    }

    async fn change_label(
        &self,
        _account: &AccountId,
        change: &LabelChange,
    ) -> ProviderResult<engine_api::LabelReceipt> {
        let mut listed = self.listed_labels.as_ref().unwrap().lock().unwrap();
        Ok(match change {
            LabelChange::Create { name, colour } => {
                let id = category(name);
                listed.push(Label::new(id.clone(), name.clone()).with_colour(*colour));
                engine_api::LabelReceipt::new(Some(id))
            }
            LabelChange::Rename { target, name } => {
                let id = category(name);
                let label = listed.iter_mut().find(|l| &l.id == target).unwrap();
                label.id = id.clone();
                label.name.clone_from(name);
                engine_api::LabelReceipt::new(Some(id))
            }
            LabelChange::Delete { target } => {
                listed.retain(|l| &l.id != target);
                engine_api::LabelReceipt::new(None)
            }
            _ => panic!("not asked of this fake"),
        })
    }
}

fn provider() -> FakeProvider {
    FakeProvider {
        messages: vec![
            with(message("m1", "a", "one"), &["project", "$seen"], &["work"]),
            with(message("m2", "a", "two"), &["project"], &["Errands"]),
        ],
        listed_labels: Some(std::sync::Mutex::new(vec![Label::new(
            category("Work"),
            "Work",
        )])),
        ..FakeProvider::new()
    }
}

#[tokio::test]
async fn the_list_comes_first_and_labels_in_use_that_it_lacks_follow() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = provider();
    assert_eq!(engine.labels(&account()).await.unwrap(), vec![]);

    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            plain(),
            &quiet(),
        )
        .await;

    let labels = engine.labels(&account()).await.unwrap();
    let ids: Vec<_> = labels.iter().map(|label| label.id.clone()).collect();
    assert_eq!(
        ids,
        [category("Work"), keyword("project"), category("Errands")],
        "listed first; \"work\" is the listed category under another capitalisation; the \
         system keyword is no label"
    );
    assert_eq!(labels[1].name, "project");
    assert_eq!(labels[1].colour, None);
    assert_eq!(labels[2].name, "Errands");
}

#[tokio::test]
async fn one_unlisted_category_is_one_label_whatever_its_capitalisation() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = FakeProvider {
        messages: vec![
            with(message("m1", "a", "one"), &[], &["Errands"]),
            with(message("m2", "a", "two"), &[], &["errands"]),
        ],
        listed_labels: Some(std::sync::Mutex::new(vec![])),
        ..FakeProvider::new()
    };
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            plain(),
            &quiet(),
        )
        .await;
    assert_eq!(engine.labels(&account()).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_renamed_or_deleted_label_is_gone_from_the_messages_when_the_call_returns() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = provider();
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            plain(),
            &quiet(),
        )
        .await;

    let renamed = engine
        .edit_label(
            &provider,
            &account(),
            "rename",
            &LabelChange::Rename {
                target: category("Work"),
                name: "Clients".into(),
            },
        )
        .await
        .unwrap();
    assert!(renamed.labels_refreshed);
    assert_eq!(
        ids(&engine).await,
        [category("Clients"), keyword("project"), category("Errands")],
        "the messages that carried Work carry Clients"
    );

    engine
        .edit_label(
            &provider,
            &account(),
            "delete",
            &LabelChange::Delete {
                target: category("Errands"),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        ids(&engine).await,
        [category("Clients"), keyword("project")]
    );
}

#[tokio::test]
async fn a_new_label_is_in_the_stored_list_when_the_call_returns() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = provider();
    let support = engine.label_support(&provider, &account()).unwrap();
    assert_eq!(support.axis, LabelAxis::Category);

    let outcome = engine
        .edit_label(
            &provider,
            &account(),
            "create-home",
            &LabelChange::Create {
                name: "Home".into(),
                colour: None,
            },
        )
        .await
        .unwrap();

    assert_eq!(outcome.label, Some(category("Home")));
    let ids: Vec<_> = engine
        .labels(&account())
        .await
        .unwrap()
        .into_iter()
        .map(|label| label.id)
        .collect();
    assert_eq!(ids, [category("Work"), category("Home")]);
}

#[tokio::test]
async fn a_provider_without_labels_has_no_support_and_refuses_a_change() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = FakeProvider::new();
    assert_eq!(engine.label_support(&provider, &account()), None);
    let err = engine
        .edit_label(
            &provider,
            &account(),
            "create",
            &LabelChange::Create {
                name: "Home".into(),
                colour: None,
            },
        )
        .await
        .expect_err("no labels");
    assert!(matches!(err, engine_api::ApiError::Sync(_)));
}

async fn ids(engine: &Engine) -> Vec<LabelId> {
    engine
        .labels(&account())
        .await
        .unwrap()
        .into_iter()
        .map(|label| label.id)
        .collect()
}
