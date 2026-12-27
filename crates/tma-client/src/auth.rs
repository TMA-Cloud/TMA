//! Sign-in, the profile, sessions and two-factor authentication.

use serde_json::{Value, json};
use tma_core::api::{
    BackupCodes, ChangePasswordRequest, CountResponse, LoginRequest, MessageResponse, MfaEnabled, MfaSetup, MfaStatus,
    PublicSignupStatus, RevokeOthersResponse, SessionList, SignupRequest, User, UserEnvelope,
};

use crate::error::ApiResult;
use crate::http::{Client, enc};

impl Client {
    pub async fn login(&self, email: &str, password: &str, mfa_code: Option<&str>) -> ApiResult<User> {
        let body =
            LoginRequest { email: email.into(), password: password.into(), mfa_code: mfa_code.map(String::from) };
        Ok(self.post::<_, UserEnvelope>("/api/login", &body).await?.user)
    }

    pub async fn signup(&self, name: Option<&str>, email: &str, password: &str) -> ApiResult<User> {
        let body = SignupRequest { email: email.into(), password: password.into(), name: name.map(String::from) };
        Ok(self.post::<_, UserEnvelope>("/api/signup", &body).await?.user)
    }

    pub async fn logout(&self) -> ApiResult<()> {
        self.post::<_, Value>("/api/logout", &json!({})).await.map(|_| ())
    }

    pub async fn logout_all(&self) -> ApiResult<()> {
        self.post::<_, Value>("/api/logout-all", &json!({})).await.map(|_| ())
    }

    pub async fn profile(&self) -> ApiResult<User> {
        self.get("/api/profile").await
    }

    pub async fn change_password(&self, old: &str, new: &str, mfa_code: Option<&str>) -> ApiResult<MessageResponse> {
        let body = ChangePasswordRequest {
            old_password: old.into(),
            new_password: new.into(),
            mfa_code: mfa_code.map(String::from),
        };
        self.post("/api/change-password", &body).await
    }

    pub async fn public_signup_status(&self) -> ApiResult<PublicSignupStatus> {
        self.get("/api/signup-status").await
    }

    pub async fn sessions(&self, refresh_ip: bool) -> ApiResult<SessionList> {
        self.get(if refresh_ip { "/api/sessions?refreshIp=true" } else { "/api/sessions" }).await
    }

    pub async fn revoke_session(&self, id: &str) -> ApiResult<MessageResponse> {
        self.delete(&format!("/api/sessions/{}", enc(id))).await
    }

    pub async fn revoke_other_sessions(&self) -> ApiResult<RevokeOthersResponse> {
        self.post("/api/sessions/revoke-others", &json!({})).await
    }

    /// Presence for the web tab; the desktop app reports through `client_heartbeat`.
    pub async fn session_heartbeat(&self) -> ApiResult<()> {
        self.post::<_, Value>("/api/sessions/heartbeat", &json!({})).await.map(|_| ())
    }

    /// Take this session off the online list without signing it out; the apps send it as they
    /// close, so a closed tab or app doesn't show as online for the rest of the heartbeat window.
    pub async fn session_offline(&self) -> ApiResult<()> {
        self.post::<_, Value>("/api/sessions/offline", &json!({})).await.map(|_| ())
    }

    /// `session_offline` for a desktop app that is quitting: it gives up after `within`, so a
    /// server that doesn't answer never holds up closing the window.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn session_offline_before_exit(&self, within: std::time::Duration) {
        // The timer has to be made inside the runtime, so inside the future it runs.
        let _ = crate::rt::block_on(async { tokio::time::timeout(within, self.session_offline()).await });
    }

    /// `session_offline` from a page that is closing: a `keepalive` fetch, which the browser
    /// finishes after the page is gone (reqwest can't ask for one).
    #[cfg(target_arch = "wasm32")]
    pub fn session_offline_on_unload(&self) {
        let Some(window) = web_sys::window() else { return };
        let init = web_sys::RequestInit::new();
        init.set_method("POST");
        // web-sys has no setter for `keepalive`.
        let _ = js_sys::Reflect::set(&init, &"keepalive".into(), &true.into());
        init.set_credentials(web_sys::RequestCredentials::Include);
        if let Ok(headers) = web_sys::Headers::new() {
            let _ = headers.set("x-requested-with", "XMLHttpRequest");
            init.set_headers(&headers);
        }
        let _ = window.fetch_with_str_and_init(&self.url("/api/sessions/offline"), &init);
    }

    pub async fn mfa_status(&self) -> ApiResult<MfaStatus> {
        self.get("/api/mfa/status").await
    }

    pub async fn mfa_setup(&self) -> ApiResult<MfaSetup> {
        self.post("/api/mfa/setup", &json!({})).await
    }

    pub async fn mfa_verify(&self, code: &str) -> ApiResult<MfaEnabled> {
        self.post("/api/mfa/verify", &json!({ "code": code })).await
    }

    pub async fn mfa_disable(&self, code: &str) -> ApiResult<Value> {
        self.post("/api/mfa/disable", &json!({ "code": code })).await
    }

    pub async fn mfa_regenerate_codes(&self, code: &str) -> ApiResult<BackupCodes> {
        self.post("/api/mfa/backup-codes/regenerate", &json!({ "code": code })).await
    }

    pub async fn mfa_backup_count(&self) -> ApiResult<i64> {
        Ok(self.get::<CountResponse>("/api/mfa/backup-codes/count").await?.count)
    }
}
