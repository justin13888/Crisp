//! What an administrator does with the server's accounts: lists, suspends,
//! and unsuspends them. The server refuses any other session with HTTP 403.

use serde::{Deserialize, Serialize};
use tsify::Tsify;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

use super::CrispServer;
use super::problem::{self, server_failure};
use crate::api::{self, types};
use crate::boundary::{failure, from_js, to_js};

/// Why an account is suspended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Tsify)]
#[serde(rename_all = "snake_case")]
pub enum SuspensionReason {
    /// It infringed someone's copyright.
    Copyright,
    /// It published something illegal.
    Illegal,
    /// It published spam.
    Spam,
    /// It harassed someone.
    Harassment,
    /// Anything else.
    Other,
}

/// The user of the server's sign-in provider an account is linked to.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct AccountLoginView {
    /// The provider's issuer URL.
    pub issuer: String,
    /// The user's id there.
    pub subject: String,
}

/// That an account is suspended.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct AccountSuspensionView {
    /// Why.
    pub reason: SuspensionReason,
    /// Since when (epoch seconds).
    pub since: i64,
}

/// An account, as an administrator sees it.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct AccountView {
    /// The `usr…` id, which names it to the server.
    pub usr_id: String,
    /// The username.
    pub username: String,
    /// When its owner last signed in (epoch seconds), or `null` when no
    /// sign-in is on record.
    #[tsify(type = "number | null")]
    pub last_sign_in_at: Option<i64>,
    /// The provider user it is linked to, if any. Accounts with the same one
    /// belong to one person.
    #[tsify(type = "AccountLoginView | null")]
    pub login: Option<AccountLoginView>,
    /// Its suspension, or `null` while it is not suspended.
    #[tsify(type = "AccountSuspensionView | null")]
    pub suspension: Option<AccountSuspensionView>,
}

/// What a suspension did.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct SuspensionOutcome {
    /// How many sessions it ended.
    pub sessions_ended: u64,
    /// The documents taken down with the account.
    pub taken_down: Vec<String>,
}

impl From<SuspensionReason> for types::Category {
    fn from(reason: SuspensionReason) -> Self {
        match reason {
            SuspensionReason::Copyright => Self::Copyright,
            SuspensionReason::Illegal => Self::Illegal,
            SuspensionReason::Spam => Self::Spam,
            SuspensionReason::Harassment => Self::Harassment,
            SuspensionReason::Other => Self::Other,
        }
    }
}

impl From<types::Category> for SuspensionReason {
    fn from(category: types::Category) -> Self {
        match category {
            types::Category::Copyright => Self::Copyright,
            types::Category::Illegal => Self::Illegal,
            types::Category::Spam => Self::Spam,
            types::Category::Harassment => Self::Harassment,
            types::Category::Other => Self::Other,
        }
    }
}

impl From<types::AccountSummary> for AccountView {
    fn from(account: types::AccountSummary) -> Self {
        Self {
            usr_id: account.usr_id,
            username: account.username,
            last_sign_in_at: account.last_sign_in_at,
            login: account.login.map(|login| AccountLoginView {
                issuer: login.issuer,
                subject: login.subject,
            }),
            suspension: account.suspension.map(|suspension| AccountSuspensionView {
                reason: suspension.reason.into(),
                since: suspension.since,
            }),
        }
    }
}

#[wasm_bindgen]
impl CrispServer {
    /// A page of the server's accounts by username, those of one provider
    /// user together. Rejects with status 403 unless the session is an
    /// administrator's.
    #[wasm_bindgen(unchecked_return_type = "Promise<AccountView[]>")]
    pub fn accounts(&self, limit: u32, offset: u32) -> js_sys::Promise {
        let client = self.client();
        future_to_promise(async move {
            let params = api::ListAccountsParams::default()
                .limit(u64::from(limit))
                .offset(u64::from(offset));
            let list = client?
                .list_accounts(params)
                .await
                .map_err(|e| server_failure!("reading the accounts", &e))?
                .into_inner();
            let accounts: Vec<AccountView> = list.accounts.into_iter().map(Into::into).collect();
            to_js(&accounts)
        })
    }

    /// Suspends an account, which ends its sessions and its agents' at once,
    /// and takes down everything it published when `takeDownAll`. Rejects
    /// with status 404 for an unknown account and 409 for a suspended one.
    #[wasm_bindgen(js_name = suspendAccount, unchecked_return_type = "Promise<SuspensionOutcome>")]
    pub fn suspend_account(
        &self,
        #[wasm_bindgen(js_name = usrId)] usr_id: &str,
        #[wasm_bindgen(unchecked_param_type = "SuspensionReason")] reason: JsValue,
        #[wasm_bindgen(js_name = takeDownAll)] take_down_all: bool,
    ) -> js_sys::Promise {
        let client = self.client();
        let usr_id = usr_id.to_owned();
        let reason: Result<SuspensionReason, JsValue> = from_js(reason, "suspension reason");
        future_to_promise(async move {
            let request = types::SuspendRequest {
                reason: reason?.into(),
                take_down_all: Some(take_down_all),
            };
            let done = client?
                .suspend(usr_id, &request)
                .await
                .map_err(|e| server_failure!("suspending the account", &e))?
                .into_inner();
            to_js(&SuspensionOutcome {
                sessions_ended: done.sessions_ended,
                taken_down: done.taken_down,
            })
        })
    }

    /// Lifts an account's suspension; what was taken down with it stays
    /// down. Rejects with status 404 when it is not suspended.
    #[wasm_bindgen(js_name = unsuspendAccount, unchecked_return_type = "Promise<void>")]
    pub fn unsuspend_account(
        &self,
        #[wasm_bindgen(js_name = usrId)] usr_id: &str,
    ) -> js_sys::Promise {
        let client = self.client();
        let usr_id = usr_id.to_owned();
        future_to_promise(async move {
            client?
                .unsuspend(usr_id)
                .await
                .map_err(|e| server_failure!("lifting the suspension", &e))?;
            Ok(JsValue::UNDEFINED)
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{AccountView, SuspensionReason};
    use crate::api::types;

    #[test]
    fn an_account_arrives_as_the_server_describes_it() {
        let full = json!({
            "usr_id": "usr1ada",
            "username": "ada",
            "last_sign_in_at": 20,
            "login": { "issuer": "https://id.example", "subject": "42" },
            "suspension": { "reason": "spam", "since": 30 },
        });
        let bare = json!({
            "usr_id": "usr1bob",
            "username": "bob",
            "last_sign_in_at": null,
            "login": null,
            "suspension": null,
        });
        for body in [full, bare] {
            let sent: types::AccountSummary = serde_json::from_value(body.clone()).unwrap();
            assert_eq!(serde_json::to_value(AccountView::from(sent)).unwrap(), body);
        }
    }

    #[test]
    fn reasons_are_the_servers_categories() {
        for reason in ["copyright", "illegal", "spam", "harassment", "other"] {
            let ours: SuspensionReason = serde_json::from_value(json!(reason)).unwrap();
            let theirs = types::Category::from(ours);
            assert_eq!(serde_json::to_value(theirs).unwrap(), json!(reason));
            let theirs: types::Category = serde_json::from_value(json!(reason)).unwrap();
            assert_eq!(SuspensionReason::from(theirs), ours);
        }
    }
}
