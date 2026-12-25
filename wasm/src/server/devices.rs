//! The agent devices the signed-in account approved: `crisp-mcp` on some
//! machine, on a server that signs in through an OpenID Connect provider.

use serde::{Deserialize, Serialize};
use tsify::Tsify;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::future_to_promise;

use super::CrispServer;
use super::problem::{self, server_failure};
use crate::api::types;
use crate::boundary::{failure, to_js};

/// An approved agent device.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct DeviceView {
    /// The fingerprint of its key, in hex: what names it to the server.
    pub id: String,
    /// What it called itself when it was approved.
    pub name: String,
    /// When it was approved (epoch seconds).
    pub approved_at: i64,
    /// When it last signed in (epoch seconds), or `null` before it has.
    #[tsify(type = "number | null")]
    pub last_used_at: Option<i64>,
}

/// An agent device waiting for approval.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, Tsify)]
pub struct WaitingDeviceView {
    /// The fingerprint of its key, in hex.
    pub id: String,
    /// What it calls itself.
    pub name: String,
    /// When its code stops working (epoch seconds).
    pub expires_at: i64,
}

impl From<types::DeviceInfo> for DeviceView {
    fn from(device: types::DeviceInfo) -> Self {
        Self {
            id: device.id,
            name: device.name,
            approved_at: device.approved_at,
            last_used_at: device.last_used_at,
        }
    }
}

#[wasm_bindgen]
impl CrispServer {
    /// The agent devices the account approved, newest first. Rejects with
    /// code `bad-request` (400) on a server without a provider.
    #[wasm_bindgen(unchecked_return_type = "Promise<DeviceView[]>")]
    pub fn devices(&self) -> js_sys::Promise {
        let client = self.client();
        future_to_promise(async move {
            let list = client?
                .devices()
                .await
                .map_err(|e| server_failure!("reading the devices", &e))?
                .into_inner();
            let devices: Vec<DeviceView> = list.devices.into_iter().map(Into::into).collect();
            to_js(&devices)
        })
    }

    /// The device that `code`, as a person typed it, belongs to, to show
    /// before approving it. Rejects with status 404 when no device of this
    /// account waits with that code.
    #[wasm_bindgen(js_name = reviewDevice, unchecked_return_type = "Promise<WaitingDeviceView>")]
    pub fn review_device(&self, code: &str) -> js_sys::Promise {
        let client = self.client();
        let code = code.to_owned();
        future_to_promise(async move {
            let device = client?
                .review_device(&types::ReviewDeviceRequest { code })
                .await
                .map_err(|e| server_failure!("looking up the code", &e))?
                .into_inner();
            to_js(&WaitingDeviceView {
                id: device.id,
                name: device.name,
                expires_at: device.expires_at,
            })
        })
    }

    /// Approves the device `reviewDevice` showed for `code`, named by its
    /// `id`. Rejects with status 404 when the code no longer stands for it.
    #[wasm_bindgen(js_name = approveDevice, unchecked_return_type = "Promise<DeviceView>")]
    pub fn approve_device(&self, code: &str, id: &str) -> js_sys::Promise {
        let client = self.client();
        let request = types::ApproveDeviceRequest {
            code: code.to_owned(),
            id: id.to_owned(),
        };
        future_to_promise(async move {
            let device = client?
                .approve_device(&request)
                .await
                .map_err(|e| server_failure!("approving the device", &e))?
                .into_inner();
            to_js(&DeviceView::from(device))
        })
    }

    /// Removes an approved device, which signs it out at once.
    #[wasm_bindgen(js_name = removeDevice, unchecked_return_type = "Promise<void>")]
    pub fn remove_device(&self, id: &str) -> js_sys::Promise {
        let client = self.client();
        let id = id.to_owned();
        future_to_promise(async move {
            client?
                .remove_device(id)
                .await
                .map_err(|e| server_failure!("removing the device", &e))?;
            Ok(JsValue::UNDEFINED)
        })
    }
}
