//! Pairing invitations belong to a specific host, role and session. The
//! settings host can change independently of an open invitation.

use std::time::{Duration, Instant};

use pigcode_protocol::methods::{PairingStartResult, PairingViewResult, RelayViewResult};
use pigcode_protocol::{DeviceRole, DeviceSummary, HostId};
use rune::Pixels;
use uuid::Uuid;

use super::{DesktopState, PrimaryNav, RemoteHostDialog, SettingsSection};
use crate::host_bridge::BridgeCommand;

pub(crate) struct ActivePairingState {
    pub host_id: HostId,
    pub started: PairingStartResult,
    pub view: Option<PairingViewResult>,
    pub qr: Option<Pixels>,
    next_poll: Instant,
}

impl ActivePairingState {
    pub fn remaining_seconds(&self) -> i64 {
        self.started
            .expires_at
            .saturating_sub(chrono::Utc::now().timestamp_millis())
            .max(0)
            .saturating_add(999)
            / 1000
    }

    pub fn payload(&self) -> &str {
        match self.started.role {
            DeviceRole::Mobile => &self.started.payload_json,
            DeviceRole::Desktop => self
                .started
                .pairing_uri
                .as_deref()
                .unwrap_or(&self.started.payload_json),
        }
    }

    fn matches_view(&self, view: &PairingViewResult) -> bool {
        view.active
            && view.session_id.as_ref() == Some(&self.started.session_id)
            && view.role == Some(self.started.role)
    }
}

/// Keep just one texture per invitation, including a four-module white quiet
/// zone. A view made from individual cells has thousands of layout nodes.
fn qr_pixels(payload: &str) -> Option<Pixels> {
    let code = qrcode::QrCode::new(payload.as_bytes()).ok()?;
    let width = code.width();
    const SCALE: usize = 4;
    const BORDER: usize = 4;
    let side = (width + 2 * BORDER) * SCALE;
    let mut rgba = vec![255; side * side * 4];
    for y in 0..width {
        for x in 0..width {
            if code[(x, y)] == qrcode::Color::Dark {
                for dy in 0..SCALE {
                    let offset = (((y + BORDER) * SCALE + dy) * side + (x + BORDER) * SCALE) * 4;
                    for pixel in rgba[offset..offset + SCALE * 4].as_chunks_mut::<4>().0 {
                        pixel[..3].fill(0);
                    }
                }
            }
        }
    }
    Some(Pixels::from_rgba(side as u32, side as u32, rgba))
}

pub(crate) struct RevokeTarget {
    pub host_id: HostId,
    pub device_id: String,
    pub name: String,
    identity: Option<(String, String)>,
}

impl DesktopState {
    pub(crate) fn local_sharing_host(&self) -> Option<HostId> {
        self.local_host_id.clone().or_else(|| {
            self.hosts
                .iter()
                .find(|h| h.is_local)
                .map(|h| HostId(h.id.clone()))
        })
    }

    pub(crate) fn sharing_host(&self) -> HostId {
        self.settings
            .sharing_target
            .clone()
            .unwrap_or_else(|| self.settings_target_host_id())
    }

    pub(crate) fn devices_on(&self, host: &HostId) -> &[DeviceSummary] {
        if self.settings.active_host_id == host.0 {
            &self.settings.devices
        } else {
            self.store.host_slot(host).map_or(&[], |slot| &slot.devices)
        }
    }

    pub(crate) fn sharing_relay(&self) -> Option<&RelayViewResult> {
        let host = self.sharing_host();
        if self.settings.active_host_id == host.0 {
            self.settings.relay_view.as_ref()
        } else {
            self.store.host_slot(&host)?.relay_view.as_ref()
        }
    }

    pub(crate) fn open_sharing_relay_settings(&mut self) {
        let host = self.sharing_host();
        self.close_remote_host_dialog(true);
        if let Some(meta) = self.host_meta(&host.0) {
            self.select_settings_host(host.0, meta.name.clone());
        }
        self.open_settings(SettingsSection::Daemon);
    }

    pub(crate) fn save_sharing_name(&mut self) {
        let host_id = self.sharing_host();
        let host_name = self.settings.share_name_edit.text.trim().to_owned();
        if host_name.is_empty() {
            self.show_toast("主机名不能为空");
            return;
        }
        self.settings.share_editing_name = false;
        if self.live_mode {
            self.send_bridge(BridgeCommand::HostSetName { host_id, host_name });
        } else if let Some(host) = self.hosts.iter_mut().find(|host| host.id == host_id.0) {
            host.name = host_name;
        }
    }

    pub(crate) fn pairing_role(&self) -> DeviceRole {
        if self.settings.pairing_role_mobile {
            DeviceRole::Mobile
        } else {
            DeviceRole::Desktop
        }
    }

    pub(crate) fn current_invitation(&self) -> Option<&ActivePairingState> {
        if self.settings.pairing_pending.is_some() {
            return None;
        }
        self.settings.active_pairing.as_ref().filter(|active| {
            active.host_id == self.sharing_host()
                && active.started.role == self.pairing_role()
                && active.remaining_seconds() > 0
        })
    }

    pub(crate) fn select_pairing_role(&mut self, mobile: bool) {
        if self.settings.pairing_role_mobile != mobile
            || self
                .settings
                .active_pairing
                .as_ref()
                .is_some_and(|a| a.host_id != self.sharing_host())
        {
            self.cancel_pairing();
            self.settings.pairing_role_mobile = mobile;
        }
    }

    pub(crate) fn start_pairing(&mut self) {
        if !self.live_mode {
            self.show_toast("配对码有效期已刷新为 3 分钟");
            return;
        }
        if self.settings.pairing_pending.is_some() {
            return;
        }
        let role = self.pairing_role();
        if role == DeviceRole::Mobile && !self.sharing_relay().is_some_and(|r| r.configured) {
            self.show_toast("请先为此主机配置中继");
            return;
        }
        let host_id = self.sharing_host();
        let request_id = Uuid::new_v4();
        self.settings.pairing_pending = Some(request_id);
        self.send_bridge(BridgeCommand::PairingStart {
            host_id,
            role,
            request_id,
        });
    }

    pub(crate) fn pairing_started(
        &mut self,
        host_id: HostId,
        request_id: Uuid,
        started: PairingStartResult,
        view: Option<PairingViewResult>,
    ) {
        let expected = self.settings.pairing_pending == Some(request_id);
        if expected {
            self.settings.pairing_pending = None;
        }
        if !expected || self.sharing_host() != host_id || self.pairing_role() != started.role {
            self.send_bridge(BridgeCommand::PairingCancel {
                host_id,
                session_id: started.session_id,
            });
            return;
        }
        let mut active = ActivePairingState {
            host_id,
            started,
            view: None,
            qr: None,
            next_poll: Instant::now() + Duration::from_secs(1),
        };
        if active.remaining_seconds() == 0 || view.as_ref().is_some_and(|v| !active.matches_view(v))
        {
            self.settings.active_pairing = None;
            self.show_toast("邀请已失效，请重新生成");
            return;
        }
        active.qr = qr_pixels(active.payload());
        active.view = view;
        self.settings.active_pairing = Some(active);
    }

    pub(crate) fn update_pairing_view(
        &mut self,
        host_id: &HostId,
        session_id: &str,
        view: PairingViewResult,
    ) {
        let Some(current) = self.settings.active_pairing.as_mut() else {
            return;
        };
        if current.host_id != *host_id || current.started.session_id != session_id {
            return;
        }
        if current.matches_view(&view) && current.remaining_seconds() > 0 {
            current.view = Some(view);
        } else {
            self.settings.active_pairing = None;
        }
    }

    pub(crate) fn poll_pairing(&mut self, tx: &mut rune::Tx) -> bool {
        let Some(active) = &mut self.settings.active_pairing else {
            return false;
        };
        if active.remaining_seconds() == 0 {
            self.settings.active_pairing = None;
            return true;
        }
        if self.nav != PrimaryNav::Settings
            || !matches!(
                self.settings.section,
                SettingsSection::RemoteHosts | SettingsSection::Mobile
            )
        {
            return false;
        }
        let now = Instant::now();
        let due = now >= active.next_poll;
        if due {
            active.next_poll = now + Duration::from_secs(1);
        }
        tx.wake_after(active.next_poll.saturating_duration_since(now));
        if due {
            let host_id = active.host_id.clone();
            let session_id = active.started.session_id.clone();
            self.send_bridge(BridgeCommand::PairingView {
                host_id,
                session_id,
            });
        }
        due
    }

    pub(crate) fn confirm_pairing(&mut self, session: &str, code: &str) {
        let Some(active) = self.current_invitation() else {
            return;
        };
        let visible = active
            .view
            .as_ref()
            .and_then(|v| v.verification_code.as_deref());
        if active.started.session_id != session
            || visible != Some(code)
            || code.len() != 6
            || !code.bytes().all(|c| c.is_ascii_digit())
        {
            self.show_toast("配对请求已变化，请重新核对确认码");
            return;
        }
        self.send_bridge(BridgeCommand::PairingConfirm {
            host_id: active.host_id.clone(),
            session_id: session.to_owned(),
            verification_code: code.to_owned(),
        });
    }

    pub(crate) fn cancel_pairing(&mut self) {
        self.settings.pairing_pending = None;
        if let Some(active) = self.settings.active_pairing.take()
            && self.live_mode
        {
            self.send_bridge(BridgeCommand::PairingCancel {
                host_id: active.host_id,
                session_id: active.started.session_id,
            });
        }
    }

    fn device_host(&self) -> HostId {
        if self.settings.remote_host_dialog == Some(RemoteHostDialog::ShareComputer) {
            self.sharing_host()
        } else {
            self.settings_target_host_id()
        }
    }

    pub(crate) fn request_device_revoke(&mut self, device_id: &str, name: &str) {
        let host_id = self.device_host();
        let identity = self
            .devices_on(&host_id)
            .iter()
            .find(|d| d.device_id.0 == device_id && d.name == name)
            .map(|d| (d.public_key.clone(), d.paired_at.clone()));
        if self.live_mode && identity.is_none() {
            self.show_toast("设备列表已更新，请重新选择");
            return;
        }
        self.settings.pending_revoke = Some(RevokeTarget {
            host_id,
            device_id: device_id.to_owned(),
            name: name.to_owned(),
            identity,
        });
    }

    pub(crate) fn confirm_device_revoke(&mut self) {
        let Some(target) = self.settings.pending_revoke.take() else {
            return;
        };
        if !self.live_mode {
            self.show_toast(format!("已吊销设备「{}」", target.name));
            return;
        }
        if self.device_host() != target.host_id
            || !self.devices_on(&target.host_id).iter().any(|d| {
                d.device_id.0 == target.device_id
                    && d.name == target.name
                    && target
                        .identity
                        .as_ref()
                        .is_some_and(|(key, paired)| *key == d.public_key && *paired == d.paired_at)
            })
        {
            self.show_toast("主机或配对设备已变化，请重新选择");
            return;
        }
        self.send_bridge(BridgeCommand::DeviceRevoke {
            host_id: target.host_id,
            device_id: pigcode_protocol::DeviceId(target.device_id),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_bridge::{BridgeCommand, BridgeEvent, HostBridge};
    use pigcode_protocol::{DeviceId, DevicePlatform, HostSummary};
    use rune::{Env, Runtime};

    fn live() -> (
        DesktopState,
        tokio::sync::mpsc::UnboundedReceiver<BridgeCommand>,
    ) {
        let (bridge, rx) = HostBridge::mock_channel();
        let mut s = DesktopState::new_live();
        s.attach_host_bridge(bridge);
        for (id, local) in [("here", true), ("other", false)] {
            s.store.register_host(HostSummary {
                id: HostId(id.into()),
                is_local: local,
                name: id.into(),
                protocol_version: 1,
            });
        }
        s.local_host_id = Some(HostId("here".into()));
        s.settings.active_host_id = "other".into();
        s.sync_from_store();
        (s, rx)
    }

    fn started(session: &str, role: DeviceRole) -> PairingStartResult {
        PairingStartResult {
            session_id: session.into(),
            role,
            expires_at: chrono::Utc::now().timestamp_millis() + 180_000,
            pairing_uri: Some("pigcode://pair/test".into()),
            payload_json: r#"{"test":true}"#.into(),
        }
    }

    fn view(session: &str, role: DeviceRole) -> PairingViewResult {
        PairingViewResult {
            active: true,
            session_id: Some(session.into()),
            role: Some(role),
            stage: Some(pigcode_protocol::pairing::HandshakeStage::Approval),
            verification_code: Some("482916".into()),
            device_name: Some("test".into()),
            expires_at: None,
        }
    }

    #[test]
    fn sharing_this_computer_does_not_use_or_replace_the_remote_settings_target() {
        let (mut s, mut rx) = live();
        s.settings.relay_token_edit.replace_text("remote-draft");
        s.open_local_share_dialog(false);
        s.start_pairing();
        s.start_pairing();
        let BridgeCommand::PairingStart {
            host_id,
            role,
            request_id,
        } = rx.try_recv().unwrap()
        else {
            panic!("missing start")
        };
        assert_eq!(host_id.0, "here");
        assert_eq!(role, DeviceRole::Desktop);
        assert_eq!(s.settings.active_host_id, "other");
        assert_eq!(s.settings.relay_token_edit.text, "remote-draft");
        assert!(rx.try_recv().is_err());
        s.pairing_started(host_id.clone(), request_id, started("one", role), None);
        assert_eq!(
            s.current_invitation().unwrap().payload(),
            "pigcode://pair/test"
        );
        s.update_pairing_view(&host_id, "expired", view("expired", role));
        assert!(s.current_invitation().unwrap().view.is_none());
        s.update_pairing_view(&host_id, "one", view("one", role));
        s.confirm_pairing("other", "482916");
        s.confirm_pairing("one", "111111");
        assert!(rx.try_recv().is_err());
        s.confirm_pairing("one", "482916");
        assert!(
            matches!(rx.try_recv(), Ok(BridgeCommand::PairingConfirm {host_id: id, session_id, ..}) if id == host_id && session_id == "one")
        );
        s.close_remote_host_dialog(true);
        s.open_share_computer_dialog(true);
        assert!(s.current_invitation().is_none());
        assert!(
            matches!(rx.try_recv(), Ok(BridgeCommand::PairingCancel { host_id: id, session_id }) if id == host_id && session_id == "one")
        );
    }

    #[test]
    fn changing_role_or_closing_a_pending_invite_cannot_resurrect_a_stale_code() {
        let (mut s, mut rx) = live();
        let hid = HostId("here".into());
        s.open_local_share_dialog(false);
        s.start_pairing();
        let request_id = s.settings.pairing_pending.unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(BridgeCommand::PairingStart { .. })
        ));
        s.select_pairing_role(true);
        s.apply_bridge_event(BridgeEvent::PairingStarted {
            host_id: hid.clone(),
            request_id,
            started: started("old", DeviceRole::Desktop),
            view: None,
        });
        assert!(s.current_invitation().is_none());
        assert!(
            matches!(rx.try_recv(), Ok(BridgeCommand::PairingCancel {session_id, ..}) if session_id == "old")
        );
        s.start_pairing();
        assert!(rx.try_recv().is_err(), "mobile requires a configured relay");
        s.select_pairing_role(false);
        s.start_pairing();
        let request_id = s.settings.pairing_pending.unwrap();
        s.close_remote_host_dialog(true);
        s.pairing_started(hid, request_id, started("late", DeviceRole::Desktop), None);
        assert!(s.settings.active_pairing.is_none());
    }

    #[test]
    fn invitation_expiry_and_view_ownership_gate_confirmation_and_display() {
        let (mut s, mut rx) = live();
        let host_id = HostId("here".into());
        s.open_local_share_dialog(true);
        let request = Uuid::new_v4();
        s.settings.pairing_pending = Some(request);
        let role = DeviceRole::Mobile;
        s.pairing_started(
            host_id.clone(),
            request,
            started("new", role),
            Some(view("new", role)),
        );
        let active = s.current_invitation().unwrap();
        assert_eq!(active.payload(), r#"{"test":true}"#);
        let (w, h, pixels) = active.qr.as_ref().unwrap().to_rgba().unwrap();
        assert_eq!(w, h);
        assert!(pixels[..(w * 16 * 4) as usize].iter().all(|&b| b == 255));
        assert!(pixels.contains(&0));
        s.settings
            .active_pairing
            .as_mut()
            .unwrap()
            .started
            .expires_at = 0;
        assert!(s.current_invitation().is_none());
        s.confirm_pairing("new", "482916");
        assert!(rx.try_recv().is_err());
        s.settings.pairing_pending = Some(request);
        s.pairing_started(
            host_id,
            request,
            started("new", role),
            Some(view("different", role)),
        );
        assert!(s.current_invitation().is_none());
    }

    #[test]
    fn revoke_requires_a_current_device_and_an_explicit_second_click() {
        let (mut s, mut rx) = live();
        let device = DeviceSummary {
            device_id: DeviceId("phone".into()),
            name: "手机".into(),
            role: DeviceRole::Mobile,
            platform: DevicePlatform::Ios,
            public_key: "key".into(),
            paired_at: "first".into(),
            last_seen_at: None,
            relay_revision: None,
            online: true,
            extensions: None,
        };
        s.settings.devices.push(device);
        s.request_device_revoke("phone", "手机");
        assert!(rx.try_recv().is_err());
        s.settings.devices[0].paired_at = "new".into();
        s.confirm_device_revoke();
        assert!(rx.try_recv().is_err());
        s.request_device_revoke("phone", "手机");
        s.settings.active_host_id = "here".into();
        s.confirm_device_revoke();
        assert!(rx.try_recv().is_err());
        s.settings.active_host_id = "other".into();
        s.request_device_revoke("phone", "手机");
        s.confirm_device_revoke();
        s.confirm_device_revoke();
        assert!(
            matches!(rx.try_recv(), Ok(BridgeCommand::DeviceRevoke { host_id, device_id }) if host_id.0 == "other" && device_id.0 == "phone")
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn cancelling_revoke_returns_to_the_original_settings_surface() {
        for share in [true, false] {
            let mut s = DesktopState::default();
            if share {
                s.open_local_share_dialog(false);
            } else {
                s.open_settings(SettingsSection::Mobile);
            }
            let mut rt = Runtime::new(s, crate::view, (1360., 900.), Env::new(share, 1.0));
            rt.frame(0.1);
            rt.click("dev-revoke-dev-iphone");
            rt.frame(0.2);
            assert!(rt.find("revoke-device-dialog").is_some());
            rt.click("revoke-device-cancel");
            rt.frame(0.3);
            assert!(rt.find("revoke-device-dialog").is_none());
            assert!(rt.find("dev-revoke-dev-iphone").is_some());
        }
    }
    #[test]
    fn dismissing_outgoing_pairing_ends_the_handshake_and_fences_late_responses() {
        use pigcode_protocol::pairing::{
            DESKTOP_PAIR_TYPE, DesktopPairPayload, PAIRING_PAYLOAD_VERSION,
        };
        let (mut s, mut rx) = live();
        s.open_add_remote_host_dialog(None);
        let payload = DesktopPairPayload {
            kind: DESKTOP_PAIR_TYPE.into(),
            version: PAIRING_PAYLOAD_VERSION,
            relay_url: None,
            relay_token: None,
            lan_addresses: vec!["ws://127.0.0.1:39871/ws".into()],
            host_key: pigcode_protocol::noise::StaticKeypair::generate()
                .unwrap()
                .public
                .to_base64url(),
            host_name: "test".into(),
            secret: pigcode_protocol::pairing::generate_pairing_secret().to_string(),
            expires_at: chrono::Utc::now().timestamp_millis() + 180_000,
        };
        s.settings
            .remote_pair_input
            .replace_text(payload.to_uri().unwrap());
        s.settings.remote_pair_allow_loopback = true;
        s.start_remote_host_pairing();
        s.start_remote_host_pairing();
        let (request_id, mut cancelled) = loop {
            if let BridgeCommand::PairRemoteHost {
                request_id,
                cancelled,
                ..
            } = rx.try_recv().unwrap()
            {
                break (request_id, cancelled);
            }
        };
        assert!(rx.try_recv().is_err());
        s.close_remote_host_dialog(false);
        assert!(matches!(
            cancelled.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        s.close_remote_host_dialog(true);
        assert!(matches!(
            cancelled.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
        s.open_add_remote_host_dialog(None);
        s.settings.remote_pair_name_input.replace_text("新主机");
        s.apply_bridge_event(BridgeEvent::RemotePairingAwaitingApproval {
            request_id,
            host_name: "old".into(),
            verification_code: "000000".into(),
        });
        s.apply_bridge_event(BridgeEvent::RemotePairingFinished {
            request_id,
            result: Ok(()),
        });
        assert_eq!(
            s.settings.remote_host_dialog,
            Some(RemoteHostDialog::AddServer)
        );
        assert_eq!(s.settings.remote_pair_name_input.text, "新主机");
        assert!(s.settings.remote_pairing_banner.is_none());
    }

    #[test]
    fn desktop_invitation_preview_validates_transport_before_sending_and_hides_url_credentials() {
        use crate::state_sync::parse_pair_link_preview;
        use pigcode_protocol::pairing::{
            DESKTOP_PAIR_TYPE, DesktopPairPayload, PAIRING_PAYLOAD_VERSION,
        };
        let mut payload = DesktopPairPayload {
            kind: DESKTOP_PAIR_TYPE.into(),
            version: PAIRING_PAYLOAD_VERSION,
            host_name: "测试机器".into(),
            host_key: pigcode_protocol::noise::StaticKeypair::generate()
                .unwrap()
                .public
                .to_base64url(),
            secret: pigcode_protocol::pairing::generate_pairing_secret().to_string(),
            expires_at: chrono::Utc::now().timestamp_millis() + 180_000,
            relay_url: Some("ws://127.0.0.1:18765/ws/v1/connect".into()),
            relay_token: Some("test".into()),
            lan_addresses: vec![],
        };
        let preview =
            |p: &DesktopPairPayload| parse_pair_link_preview(&p.to_uri().unwrap()).unwrap();
        if cfg!(debug_assertions) {
            let info = preview(&payload).unwrap();
            assert!(info.needs_loopback_opt_in && info.debug_relay);
            assert_eq!(info.endpoint_summary, "127.0.0.1:18765");
            let (mut s, mut rx) = live();
            s.settings
                .remote_pair_input
                .replace_text(payload.to_uri().unwrap());
            s.start_remote_host_pairing();
            assert!(s.settings.remote_pairing_request.is_none());
            assert!(rx.try_recv().is_err());
        } else {
            assert!(preview(&payload).is_err());
        }
        for url in [
            "ws://relay.example.org",
            "wss://secret:private@relay.example.org",
            "wss://relay.example.org?token=private",
        ] {
            payload.relay_url = Some(url.into());
            let error = preview(&payload).unwrap_err();
            assert!(!error.contains("private"));
        }
        payload.relay_url = Some("wss://relay.example.org".into());
        assert!(!preview(&payload).unwrap().needs_loopback_opt_in);
        payload.relay_token = None;
        assert!(preview(&payload).is_err());
    }
}
