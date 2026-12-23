//! An account that exists for one test.
//!
//! A test that asserts on an account's **state** cannot share the account with another: any write
//! moves it. The seeded and the scratch accounts are shared by every suite, so such a test makes
//! its own, and the account goes with it.

use serde_json::{Value, json};

use crate::{Harness, HarnessError};

/// The capabilities every mail call here uses.
const USING: [&str; 2] = ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"];

const PASSWORD: &str = "harness-own-pw";

/// An account of the harness's own domain, destroyed with everything in it when dropped.
#[derive(Debug)]
pub struct OwnAccount {
    harness: Harness,
    address: String,
    principal: String,
    mail_account: String,
}

impl Harness {
    /// Creates `<name>@test.local`. The name must be new to the server.
    ///
    /// # Errors
    /// Propagates transport failures, and returns [`HarnessError::Protocol`] when the server does
    /// not create the account or give it mail.
    pub fn own_account(&self, name: &str) -> Result<OwnAccount, HarnessError> {
        let refused = |answer: &Value| HarnessError::protocol("management", answer.to_string());
        let [domains] = self.manage(&[json!([
            "x:Domain/get",
            { "ids": null, "properties": ["name"] },
            "c0",
        ])])?;
        let domain = domains[1]["list"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|domain| domain["name"] == "test.local")
            .ok_or_else(|| refused(&domains))?;
        let [made] = self.manage(&[json!([
            "x:Account/set",
            { "create": { "own": {
                "@type": "User",
                "name": name,
                "domainId": domain["id"],
                "description": "one test's own",
                "credentials": { "0": { "@type": "Password", "secret": PASSWORD } },
                "roles": { "@type": "User" },
            } } },
            "c0",
        ])])?;
        let principal = made[1]["created"]["own"]["id"]
            .as_str()
            .ok_or_else(|| refused(&made))?;
        let mut account = OwnAccount {
            harness: self.clone(),
            address: format!("{name}@test.local"),
            principal: principal.to_owned(),
            mail_account: String::new(),
        };
        account.mail_account = self.mail_account_as(account.auth())?;
        Ok(account)
    }
}

impl OwnAccount {
    /// Basic-auth credentials for this account.
    #[must_use]
    pub fn auth(&self) -> (&str, &str) {
        (&self.address, PASSWORD)
    }

    /// One JMAP mail call as this account, its `accountId` added: the answer's name and
    /// arguments, a method error (`"error"`) included.
    ///
    /// # Errors
    /// Propagates transport failures, and returns [`HarnessError::Protocol`] when the request
    /// itself is refused.
    pub fn call(
        &self,
        method: &str,
        mut arguments: Value,
    ) -> Result<(String, Value), HarnessError> {
        arguments["accountId"] = json!(self.mail_account);
        let body = json!({ "using": USING, "methodCalls": [[method, arguments, "c0"]] });
        let answer = self
            .harness
            .jmap_post_as(self.auth(), body.to_string().as_bytes())?;
        if answer.status != 200 {
            let detail = format!("{method} returned HTTP {}", answer.status);
            return Err(HarnessError::protocol("jmap", detail));
        }
        let mut answer: Value = serde_json::from_slice(&answer.body)?;
        let name = answer["methodResponses"][0][0].as_str().unwrap_or_default();
        let name = name.to_owned();
        Ok((name, answer["methodResponses"][0][1].take()))
    }
}

impl Drop for OwnAccount {
    fn drop(&mut self) {
        let gone = self.harness.manage(&[json!([
            "x:Account/set",
            { "destroy": [self.principal] },
            "c0",
        ])]);
        let destroyed =
            matches!(&gone, Ok([answer]) if answer[1]["destroyed"][0] == *self.principal);
        if !destroyed {
            eprintln!("{} was left behind: {gone:?}", self.address);
        }
    }
}
