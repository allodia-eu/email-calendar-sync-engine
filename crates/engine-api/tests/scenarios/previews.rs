//! Previews read from cached bodies through the facade, with no provider.

use engine_api::Engine;

use super::{
    cases::{no_observer, warm},
    *,
};

#[tokio::test]
async fn previews_come_from_cached_bodies_only_and_cut_on_a_char_boundary() {
    let engine = Engine::open_in_memory().unwrap();
    let provider = SimProvider::new(messages(3), 3);
    engine
        .sync_mail(
            core::slice::from_ref(&provider),
            &account(),
            responsive(),
            &no_observer(),
        )
        .await;
    // Warm only the newest message: the other two have no cached body.
    let newest = engine.mail_missing_body(&[account()], 1).await.unwrap();
    warm(&engine, &provider, &newest).await;
    let warmed = newest[0].mail.key.clone();
    let cold = engine.mail_missing_body(&[account()], 50).await.unwrap();
    assert_eq!(cold.len(), 2);

    // The provider is gone: nothing below can reach it, the engine reads its own store.
    let mut keys = vec![warmed.clone(), warmed.clone()];
    keys.extend(cold.iter().map(|row| row.mail.key.clone()));
    let previews = engine.message_previews(&account(), &keys, 6).await.unwrap();
    assert_eq!(previews.len(), 1, "an unwarmed key is absent, not blank");
    assert_eq!(previews[&warmed], "warmed");

    // Longer than the text: the whole of it. Zero: nothing at all.
    let whole = engine
        .message_previews(&account(), core::slice::from_ref(&warmed), 1_000)
        .await
        .unwrap();
    assert_eq!(whole[&warmed], "warmed body");
    assert!(
        engine
            .message_previews(&account(), core::slice::from_ref(&warmed), 0)
            .await
            .unwrap()
            .is_empty()
    );
}
