//! [`MockStorage`]'s agent-device half. One mutex guards every operation,
//! standing in for the PostgreSQL row locks.

use async_trait::async_trait;
use crisp_server::db::session;
use crisp_server::storage::{Device, DeviceRequest, DeviceSession, DeviceStore, Validity};
use sea_orm::DbErr;

use super::mock::MockStorage;
use super::now;
use super::rows::session_model;

/// The mock's `device*` tables.
#[derive(Default)]
pub struct DeviceTables {
    /// `usr_id` and a device it approved.
    pub approved: Vec<(String, Device)>,
    /// Devices waiting for approval.
    pub requests: Vec<DeviceRequest>,
    /// Session digests, each with the `usr_id` and device it was issued to.
    pub sessions: Vec<(String, String, String)>,
}

impl DeviceTables {
    /// The device the session `digest` was issued to.
    pub(super) fn session(&self, digest: &str) -> Option<String> {
        let found = self.sessions.iter().find(|(token, ..)| token == digest);
        found.map(|(_, _, device)| device.clone())
    }

    fn device(&mut self, usr_id: &str, id: &str) -> Option<&mut Device> {
        let mut devices = self.approved.iter_mut();
        let found = devices.find(|(owner, device)| owner == usr_id && device.id == id);
        found.map(|(_, device)| device)
    }

    fn request(&self, matches: impl Fn(&DeviceRequest) -> bool) -> Option<DeviceRequest> {
        let live = |r: &&DeviceRequest| r.expires_at > now() && matches(r);
        self.requests.iter().find(live).cloned()
    }
}

#[async_trait]
impl DeviceStore for MockStorage {
    async fn create_device_session(
        &self,
        session: session::ActiveModel,
        id: &str,
        validity: Validity<'_>,
    ) -> Result<DeviceSession, DbErr> {
        self.check("create_device_session")?;
        let mut inner = self.inner.lock().unwrap();
        let session = session_model(session);
        let valid = inner.oidc.valid(&session.usr_id, validity);
        let devices = &mut inner.oidc.devices;
        let Some(device) = devices.device(&session.usr_id, id) else {
            return Ok(DeviceSession::Unknown);
        };
        if !valid {
            return Ok(DeviceSession::Lapsed);
        }
        device.last_used_at = Some(now());
        let issued = (session.token.clone(), session.usr_id.clone(), id.to_owned());
        devices.sessions.push(issued);
        inner.sessions.push(session);
        Ok(DeviceSession::Created)
    }

    async fn waiting_device(&self, usr_id: &str, id: &str) -> Result<Option<DeviceRequest>, DbErr> {
        self.check("waiting_device")?;
        let devices = &self.inner.lock().unwrap().oidc.devices;
        Ok(devices.request(|r| r.usr_id == usr_id && r.id == id))
    }

    async fn request_device(&self, new: DeviceRequest) -> Result<DeviceRequest, DbErr> {
        self.check("request_device")?;
        let devices = &mut self.inner.lock().unwrap().oidc.devices;
        let same = |r: &DeviceRequest| r.usr_id == new.usr_id && r.id == new.id;
        if let Some(standing) = devices.request(same) {
            return Ok(standing);
        }
        devices.requests.retain(|r| !same(r));
        devices.requests.push(new.clone());
        Ok(new)
    }

    async fn device_request(
        &self,
        usr_id: &str,
        code: &str,
    ) -> Result<Option<DeviceRequest>, DbErr> {
        self.check("device_request")?;
        let devices = &self.inner.lock().unwrap().oidc.devices;
        Ok(devices.request(|r| r.usr_id == usr_id && r.code == code))
    }

    async fn approve_device(
        &self,
        usr_id: &str,
        code: &str,
        id: &str,
        at: i64,
    ) -> Result<Option<Device>, DbErr> {
        self.check("approve_device")?;
        let devices = &mut self.inner.lock().unwrap().oidc.devices;
        let asked = |r: &DeviceRequest| r.usr_id == usr_id && r.code == code && r.id == id;
        let Some(request) = devices.request(asked) else {
            return Ok(None);
        };
        devices.requests.retain(|r| !asked(r));
        let device = Device {
            id: request.id,
            name: request.name,
            approved_at: at,
            last_used_at: None,
        };
        devices.approved.push((usr_id.to_owned(), device.clone()));
        Ok(Some(device))
    }

    async fn devices(&self, usr_id: &str) -> Result<Vec<Device>, DbErr> {
        self.check("devices")?;
        let devices = &self.inner.lock().unwrap().oidc.devices;
        let own = devices.approved.iter().filter(|(owner, _)| owner == usr_id);
        let mut own: Vec<Device> = own.map(|(_, device)| device.clone()).collect();
        own.sort_by(|a, b| (b.approved_at, &a.id).cmp(&(a.approved_at, &b.id)));
        Ok(own)
    }

    async fn remove_device(&self, usr_id: &str, id: &str) -> Result<Option<u64>, DbErr> {
        self.check("remove_device")?;
        let mut inner = self.inner.lock().unwrap();
        let devices = &mut inner.oidc.devices;
        if devices.device(usr_id, id).is_none() {
            return Ok(None);
        }
        (devices.approved).retain(|(owner, device)| !(owner == usr_id && device.id == id));
        let its = |(_, owner, device): &&(String, String, String)| owner == usr_id && device == id;
        let ended: Vec<String> = (devices.sessions.iter().filter(its))
            .map(|(token, ..)| token.clone())
            .collect();
        let before = inner.sessions.len();
        inner.sessions.retain(|s| !ended.contains(&s.token));
        Ok(Some((before - inner.sessions.len()) as u64))
    }
}
