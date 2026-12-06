//! Transparent, remotely-updatable, Ed25519-signed sponsor banner for HammerPDF.
//!
//! Design & SignPath Foundation compliance:
//! - Zero tracking, zero telemetry, zero cookies, zero user/machine identifiers.
//! - Compile-time feed URL & Ed25519 verifying key via `option_env!`, so runtime env/config
//!   cannot spoof or suppress the banner in official release builds.
//! - Strict `https://`-only destination URLs, 64 KiB manifest size cap, RFC 3339 expiry check,
//!   and Ed25519 strict signature verification on both remote fetches and disk cache reloads.
//! - Built-in open-source fallback notice when offline, unconfigured, expired, or invalid.

use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::mpsc;

use chrono::{DateTime, Utc};
use craft::host::Wake;

/// Compact bottom bar height in egui logical points.
pub(crate) const BAR_HEIGHT: f32 = 28.0;

/// Maximum manifest size accepted from disk cache or HTTPS response (64 KiB).
pub(crate) const MAX_MANIFEST_BYTES: usize = 64 * 1024;

/// Maximum length of a sponsor CTA URL in bytes.
pub(crate) const MAX_URL_LEN: usize = 512;

/// Network timeout for background manifest refresh.
#[cfg(not(target_arch = "wasm32"))]
const HTTP_TIMEOUT_SECS: u64 = 5;

/// Maximum HTTP redirects followed when fetching the manifest (HTTPS-only enforced on every hop).
#[cfg(not(target_arch = "wasm32"))]
const MAX_REDIRECTS: u32 = 3;

/// Supported manifest schema version.
pub(crate) const MANIFEST_VERSION: u32 = 1;

/// Domain separation prefix for canonical Ed25519 signing bytes.
const SIGNING_DOMAIN: &[u8] = b"HAMMERPDF_SPONSOR_V1\0";

/// Disk cache filename stored inside the app's data folder.
const CACHE_FILENAME: &str = "sponsor-cache.json";

/// Built-in fallback URL pointing to the HammerPDF open-source project.
const FALLBACK_URL: &str = "https://github.com/armmerhammer-oss/hammerpdf";

/// Optional compile-time manifest URL (`https://...`). Unset disables remote fetch cleanly.
const COMPILED_SPONSOR_URL: Option<&str> = option_env!("HAMMERPDF_SPONSOR_URL");

/// Optional compile-time Ed25519 verifying key (64 hex chars / 32 bytes).
const COMPILED_SPONSOR_PUBKEY_HEX: Option<&str> = option_env!("HAMMERPDF_SPONSOR_PUBKEY");

/// Signed remote sponsor manifest schema.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SponsorManifest {
    pub version: u32,
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub cta_label: String,
    pub url: String,
    pub badge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub signature_hex: String,
}

/// Compile-time sponsor configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SponsorConfig {
    pub(crate) url: Option<String>,
    pub(crate) pubkey_hex: Option<String>,
}

impl SponsorConfig {
    /// Reads compile-time sponsor URL and Ed25519 public key.
    ///
    /// Returns `None` fields when unset or invalid so release binaries never panic and never
    /// allow runtime overrides to hijack or blank the sponsor configuration.
    pub(crate) fn compiled() -> Self {
        let url = COMPILED_SPONSOR_URL.map(str::trim).filter(|s| !s.is_empty() && validate_https_url(s).is_ok()).map(str::to_owned);
        let pubkey_hex = COMPILED_SPONSOR_PUBKEY_HEX.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        Self { url, pubkey_hex }
    }

    /// Test-only configuration override for deterministic offline tests.
    #[cfg(test)]
    pub(crate) fn for_tests(url: Option<&str>, pubkey_hex: Option<&str>) -> Self {
        Self { url: url.map(str::to_owned), pubkey_hex: pubkey_hex.map(str::to_owned) }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn is_remote_enabled(&self) -> bool {
        self.url.as_deref().is_some_and(|u| validate_https_url(u).is_ok()) && self.pubkey_hex.as_deref().is_some_and(|k| decode_pubkey_hex(k).is_ok())
    }
}

/// Active banner payload shown in the bottom bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BannerContent {
    Fallback,
    Verified(SponsorManifest),
}

/// Runtime sponsor banner state owned by `PdfCraftApp`.
pub(crate) struct SponsorState {
    content: BannerContent,
    #[cfg(not(target_arch = "wasm32"))]
    rx: Option<mpsc::Receiver<SponsorManifest>>,
}

impl SponsorState {
    /// Initializes sponsor state from verified disk cache (if valid) and spawns a non-blocking
    /// background refresh thread when compile-time URL and public key are configured.
    pub(crate) fn new(config: SponsorConfig, cache_path: Option<PathBuf>, wake: Wake) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let now = now_utc();
            let content = match (cache_path.as_deref(), config.pubkey_hex.as_deref()) {
                (Some(path), Some(pubkey)) => match load_verified_cache(path, pubkey, now) {
                    Ok(manifest) => BannerContent::Verified(manifest),
                    Err(err) => {
                        if path.exists() {
                            log::debug!("sponsor cache rejected: {err}");
                        }
                        BannerContent::Fallback
                    }
                },
                _ => BannerContent::Fallback,
            };

            let rx = if config.is_remote_enabled() {
                let (tx, rx) = mpsc::sync_channel(1);
                spawn_refresh(config, cache_path, tx, wake);
                Some(rx)
            } else {
                None
            };

            Self { content, rx }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (config, cache_path, wake);
            Self { content: BannerContent::Fallback }
        }
    }

    /// Deterministic offline state for unit and UI integration tests (no disk cache, no network).
    pub(crate) fn offline_fallback() -> Self {
        Self {
            content: BannerContent::Fallback,
            #[cfg(not(target_arch = "wasm32"))]
            rx: None,
        }
    }

    /// Polls any completed background manifest refresh and drops expired verified manifests back
    /// to the built-in open-source fallback.
    pub(crate) fn poll(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(manifest) => {
                    self.content = BannerContent::Verified(manifest);
                    self.rx = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.rx = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let BannerContent::Verified(manifest) = &self.content
            && is_expired(manifest, now_utc())
        {
            self.content = BannerContent::Fallback;
        }
    }

    #[cfg(test)]
    pub(crate) fn active_manifest(&self) -> Option<&SponsorManifest> {
        match &self.content {
            BannerContent::Verified(m) => Some(m),
            BannerContent::Fallback => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_fallback(&self) -> bool {
        matches!(self.content, BannerContent::Fallback)
    }

    /// Test-only helper to inspect or set verified state synchronously.
    #[cfg(test)]
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn apply_verified_json_for_tests(&mut self, json: &str, pubkey_hex: &str, now: DateTime<Utc>) -> Result<(), &'static str> {
        let manifest = verify_manifest_json(json.as_bytes(), pubkey_hex, now)?;
        self.content = BannerContent::Verified(manifest);
        Ok(())
    }
}

/// Default on-disk cache location beside the app's settings/data folder.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn default_cache_path() -> Option<PathBuf> {
    crate::settings::resolution().dir.as_ref().map(|dir| dir.join(CACHE_FILENAME))
}

/// Returns current UTC time via `std::time::SystemTime`.
pub(crate) fn now_utc() -> DateTime<Utc> {
    DateTime::<Utc>::from(std::time::SystemTime::now())
}

/// Serializes the canonical signed payload for `manifest` (everything except `signature_hex`).
pub(crate) fn canonical_signing_bytes(manifest: &SponsorManifest) -> Vec<u8> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(SIGNING_DOMAIN);
    out.extend_from_slice(&manifest.version.to_be_bytes());
    push_len_prefixed(&mut out, &manifest.id);
    push_len_prefixed(&mut out, &manifest.title);
    push_len_prefixed(&mut out, &manifest.subtitle);
    push_len_prefixed(&mut out, &manifest.cta_label);
    push_len_prefixed(&mut out, &manifest.url);
    push_len_prefixed(&mut out, &manifest.badge);
    match manifest.expires_at.as_deref() {
        Some(expires) => {
            out.push(1);
            push_len_prefixed(&mut out, expires);
        }
        None => out.push(0),
    }
    out
}

fn push_len_prefixed(out: &mut Vec<u8>, text: &str) {
    let bytes = text.as_bytes();
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
}

/// Validates a sponsor destination URL: strict `https://`, bounded length, no credentials,
/// no whitespace, control characters, backslashes, or invisible bidi/zero-width characters.
pub(crate) fn validate_https_url(url: &str) -> Result<&str, &'static str> {
    if url.is_empty() || url.len() > MAX_URL_LEN {
        return Err("sponsor URL length out of range");
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("sponsor URL must use https://");
    };
    if url.chars().any(is_disallowed_url_char) {
        return Err("sponsor URL contains forbidden characters");
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err("sponsor URL authority is missing or contains userinfo");
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") || host.contains(':') {
        return Err("sponsor URL host is invalid");
    }
    if let Some(p) = port {
        let valid_port = !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n > 0);
        if !valid_port {
            return Err("sponsor URL port is invalid");
        }
    }
    Ok(url)
}

fn is_disallowed_url_char(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || c == '\\'
        || matches!(
            c,
            '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
        )
}

fn validate_text_field(value: &str, allow_empty: bool, max_chars: usize) -> Result<(), &'static str> {
    let trimmed = value.trim();
    if !allow_empty && trimmed.is_empty() {
        return Err("required sponsor field is empty");
    }
    if value.chars().count() > max_chars {
        return Err("sponsor field exceeds maximum length");
    }
    if value.chars().any(char::is_control) {
        return Err("sponsor field contains control characters");
    }
    Ok(())
}

fn is_expired(manifest: &SponsorManifest, now: DateTime<Utc>) -> bool {
    let Some(raw) = manifest.expires_at.as_deref() else {
        return false;
    };
    match DateTime::parse_from_rfc3339(raw.trim()) {
        Ok(dt) => dt.with_timezone(&Utc) <= now,
        Err(_) => true,
    }
}

/// Validates schema, text bounds, URL safety, and expiration timestamp (without signature check).
pub(crate) fn validate_manifest_fields(manifest: &SponsorManifest, now: DateTime<Utc>) -> Result<(), &'static str> {
    if manifest.version != MANIFEST_VERSION {
        return Err("unsupported sponsor manifest version");
    }
    validate_text_field(&manifest.id, false, 128)?;
    validate_text_field(&manifest.title, false, 160)?;
    validate_text_field(&manifest.subtitle, true, 240)?;
    validate_text_field(&manifest.cta_label, false, 64)?;
    validate_text_field(&manifest.badge, false, 48)?;
    validate_https_url(&manifest.url)?;
    if let Some(raw) = manifest.expires_at.as_deref() {
        let parsed = DateTime::parse_from_rfc3339(raw.trim()).map_err(|_| "invalid expires_at RFC 3339 timestamp")?;
        if parsed.with_timezone(&Utc) <= now {
            return Err("sponsor manifest is expired");
        }
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_hex_exact<const N: usize>(hex: &str) -> Result<[u8; N], &'static str> {
    let s = hex.trim();
    if s.len() != N * 2 {
        return Err("unexpected hex length");
    }
    let mut out = [0u8; N];
    let bytes = s.as_bytes();
    for i in 0..N {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

#[cfg(not(target_arch = "wasm32"))]
fn hex_nibble(b: u8) -> Result<u8, &'static str> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("invalid hex character"),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_pubkey_hex(pubkey_hex: &str) -> Result<ed25519_dalek::VerifyingKey, &'static str> {
    let raw = decode_hex_exact::<32>(pubkey_hex)?;
    ed25519_dalek::VerifyingKey::from_bytes(&raw).map_err(|_| "invalid Ed25519 public key")
}

/// Parses raw manifest bytes (<= 64 KiB), validates all fields + URL + expiry, and verifies the
/// Ed25519 signature strictly against `pubkey_hex`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn verify_manifest_json(bytes: &[u8], pubkey_hex: &str, now: DateTime<Utc>) -> Result<SponsorManifest, &'static str> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err("sponsor manifest exceeds 64 KiB limit");
    }
    let manifest: SponsorManifest = serde_json::from_slice(bytes).map_err(|_| "invalid sponsor manifest JSON")?;
    validate_manifest_fields(&manifest, now)?;
    let verifying_key = decode_pubkey_hex(pubkey_hex)?;
    let sig_bytes = decode_hex_exact::<64>(&manifest.signature_hex)?;
    let signature = ed25519_dalek::Signature::from_bytes(&sig_bytes);
    let payload = canonical_signing_bytes(&manifest);
    verifying_key.verify_strict(&payload, &signature).map_err(|_| "Ed25519 signature verification failed")?;
    Ok(manifest)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn load_verified_cache(path: &Path, pubkey_hex: &str, now: DateTime<Utc>) -> Result<SponsorManifest, &'static str> {
    use std::io::Read as _;
    let file = std::fs::File::open(path).map_err(|_| "unable to open sponsor cache")?;
    if let Ok(meta) = file.metadata()
        && meta.len() > MAX_MANIFEST_BYTES as u64
    {
        return Err("sponsor cache exceeds 64 KiB limit");
    }
    let mut buf = Vec::new();
    file.take((MAX_MANIFEST_BYTES as u64).saturating_add(1)).read_to_end(&mut buf).map_err(|_| "unable to read sponsor cache")?;
    verify_manifest_json(&buf, pubkey_hex, now)
}

#[cfg(not(target_arch = "wasm32"))]
fn write_verified_cache(path: &Path, bytes: &[u8]) {
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        if std::fs::rename(&tmp, path).is_err() {
            // Windows rename can fail if target exists; fall back to direct overwrite.
            let _ = std::fs::write(path, bytes);
            let _ = std::fs::remove_file(&tmp);
        }
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn spawn_refresh(config: SponsorConfig, cache_path: Option<PathBuf>, tx: mpsc::SyncSender<SponsorManifest>, wake: Wake) {
    let Some(url) = config.url else { return };
    let Some(pubkey_hex) = config.pubkey_hex else { return };
    let _ = std::thread::Builder::new().name("hammerpdf-sponsor".into()).spawn(move || match fetch_and_verify(&url, &pubkey_hex, now_utc()) {
        Ok((raw_bytes, manifest)) => {
            if let Some(path) = cache_path.as_deref() {
                write_verified_cache(path, &raw_bytes);
            }
            let _ = tx.try_send(manifest);
            wake.wake();
        }
        Err(err) => {
            log::debug!("sponsor refresh skipped: {err}");
        }
    });
}

#[cfg(not(target_arch = "wasm32"))]
fn fetch_and_verify(url: &str, pubkey_hex: &str, now: DateTime<Utc>) -> Result<(Vec<u8>, SponsorManifest), String> {
    use std::io::Read as _;
    use std::time::Duration;

    validate_https_url(url).map_err(str::to_owned)?;
    let tls = ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build();
    let agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(HTTP_TIMEOUT_SECS)))
        .timeout_global(Some(Duration::from_secs(HTTP_TIMEOUT_SECS)))
        .http_status_as_error(true)
        .max_redirects(MAX_REDIRECTS)
        .user_agent("HammerPDF")
        .build()
        .new_agent();

    let mut resp = agent.get(url).header("Accept", "application/json").call().map_err(|e| format!("sponsor fetch failed: {e}"))?;

    if let Some(announced) = resp.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok())
        && announced > MAX_MANIFEST_BYTES as u64
    {
        return Err("sponsor manifest Content-Length exceeds 64 KiB".to_owned());
    }

    let mut bytes = Vec::new();
    resp.body_mut()
        .with_config()
        .reader()
        .take((MAX_MANIFEST_BYTES as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| format!("reading sponsor response: {e}"))?;

    let manifest = verify_manifest_json(&bytes, pubkey_hex, now).map_err(str::to_owned)?;
    Ok((bytes, manifest))
}

/// Renders the compact bottom sponsor bar using `ui.visuals()` and returns a validated `https://`
/// URL if the user activated the CTA button.
pub(crate) fn show_bar(ui: &mut egui::Ui, state: &SponsorState, modal_open: bool) -> Option<String> {
    let visuals = ui.visuals().clone();
    let (badge, title, subtitle, cta_label, url): (&str, &str, &str, &str, &str) = match &state.content {
        BannerContent::Fallback => (
            tl!("Open Source"),
            "HammerPDF",
            tl!("Free, open-source Thai PDF workspace · MIT / Apache-2.0 · No tracking"),
            tl!("View Source"),
            FALLBACK_URL,
        ),
        BannerContent::Verified(m) => (&m.badge, &m.title, &m.subtitle, &m.cta_label, &m.url),
    };

    let mut open_url = None;
    ui.horizontal_centered(|ui| {
        // Lay out the CTA button on the right first so narrow windows truncate the subtitle rather
        // than clipping the primary action button off-screen.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let btn = egui::Button::new(egui::RichText::new(cta_label).small().color(visuals.strong_text_color()))
                .fill(visuals.widgets.inactive.bg_fill)
                .stroke(visuals.widgets.inactive.bg_stroke);
            let resp = ui.add_enabled(!modal_open, btn).on_hover_text(url);
            if resp.clicked() && validate_https_url(url).is_ok() {
                open_url = Some(url.to_owned());
            }

            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                egui::Frame::NONE
                    .fill(visuals.widgets.inactive.bg_fill)
                    .stroke(visuals.widgets.noninteractive.bg_stroke)
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(6, 1))
                    .show(ui, |ui| {
                        ui.add(egui::Label::new(egui::RichText::new(badge).small().strong().color(visuals.strong_text_color())).selectable(false));
                    });

                ui.add(egui::Label::new(egui::RichText::new(title).small().strong().color(visuals.strong_text_color())).selectable(false));

                if !subtitle.is_empty() {
                    ui.add(
                        egui::Label::new(egui::RichText::new(format!("— {subtitle}")).small().color(visuals.text_color()))
                            .truncate()
                            .selectable(false),
                    );
                }
            });
        });
    });
    open_url
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer as _, SigningKey};
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    fn encode_hex(bytes: &[u8]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    }

    fn test_keypair() -> (SigningKey, String) {
        let secret = [0x42u8; 32];
        let sk = SigningKey::from_bytes(&secret);
        let pk_hex = encode_hex(&sk.verifying_key().to_bytes());
        (sk, pk_hex)
    }

    fn sign_manifest(sk: &SigningKey, mut manifest: SponsorManifest) -> SponsorManifest {
        let payload = canonical_signing_bytes(&manifest);
        let sig = sk.sign(&payload);
        manifest.signature_hex = encode_hex(&sig.to_bytes());
        manifest
    }

    fn sample_manifest(expires_at: Option<&str>) -> SponsorManifest {
        SponsorManifest {
            version: MANIFEST_VERSION,
            id: "sponsor-2026-q4".to_owned(),
            title: "Example Open Source Sponsor".to_owned(),
            subtitle: "Supporting Thai open-source PDF tooling".to_owned(),
            cta_label: "Visit Sponsor".to_owned(),
            url: "https://example.org/hammerpdf".to_owned(),
            badge: "Sponsor".to_owned(),
            expires_at: expires_at.map(str::to_owned),
            signature_hex: String::new(),
        }
    }

    #[test]
    fn valid_signed_manifest_verifies_and_tampers_fail() {
        let (sk, pk_hex) = test_keypair();
        let now = DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap().with_timezone(&Utc);
        let signed = sign_manifest(&sk, sample_manifest(Some("2027-01-01T00:00:00Z")));
        let json = serde_json::to_vec(&signed).unwrap();

        let verified = verify_manifest_json(&json, &pk_hex, now).expect("valid manifest must verify");
        assert_eq!(verified, signed);

        let mut tampered = signed.clone();
        tampered.url = "https://evil.example.net/phish".to_owned();
        let tampered_json = serde_json::to_vec(&tampered).unwrap();
        assert!(verify_manifest_json(&tampered_json, &pk_hex, now).is_err(), "tampered URL must fail verification");

        let mut tampered_title = signed;
        tampered_title.title = "Tampered".to_owned();
        let tampered_title_json = serde_json::to_vec(&tampered_title).unwrap();
        assert!(verify_manifest_json(&tampered_title_json, &pk_hex, now).is_err(), "tampered title must fail verification");
    }

    #[test]
    fn expired_and_oversized_manifests_are_rejected() {
        let (sk, pk_hex) = test_keypair();
        let now = DateTime::parse_from_rfc3339("2026-12-06T00:00:00Z").unwrap().with_timezone(&Utc);
        let expired = sign_manifest(&sk, sample_manifest(Some("2026-12-01T00:00:00Z")));
        let expired_json = serde_json::to_vec(&expired).unwrap();
        assert!(verify_manifest_json(&expired_json, &pk_hex, now).is_err(), "expired manifest must fail");

        let oversized = vec![b' '; MAX_MANIFEST_BYTES + 1];
        assert!(verify_manifest_json(&oversized, &pk_hex, now).is_err(), "oversized manifest must fail");
    }

    #[test]
    fn strict_https_url_validation_rejects_unsafe_schemes_and_control_chars() {
        assert!(validate_https_url("https://example.org/path?a=1#frag").is_ok());
        assert!(validate_https_url("https://example.org:8443/sponsor").is_ok());

        for bad in [
            "",
            "http://example.org",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "data:text/html,hi",
            "https://",
            "https://user:pass@example.org",
            "https://example.org/with space",
            "https://example.org/with\nnewline",
            "https://example.org/with\\backslash",
            "https://example.org/\u{200B}hidden",
            "https://.bad.example.org",
            "https://example..org",
            "https://example.org:0",
        ] {
            assert!(validate_https_url(bad).is_err(), "URL should be rejected: {bad:?}");
        }

        let too_long = format!("https://example.org/{}", "a".repeat(MAX_URL_LEN));
        assert!(validate_https_url(&too_long).is_err(), "URL exceeding 512 bytes must be rejected");
    }

    #[test]
    fn disk_cache_reverification_rejects_tampered_cache_and_accepts_valid_cache() {
        let (sk, pk_hex) = test_keypair();
        let now = DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap().with_timezone(&Utc);
        let signed = sign_manifest(&sk, sample_manifest(Some("2027-01-01T00:00:00Z")));
        let json = serde_json::to_vec(&signed).unwrap();

        let dir = std::env::temp_dir().join(format!("hammerpdf_sponsor_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cache = dir.join("sponsor-cache.json");

        std::fs::write(&cache, &json).unwrap();
        let loaded = load_verified_cache(&cache, &pk_hex, now).expect("valid cache must load");
        assert_eq!(loaded.id, signed.id);

        let mut tampered = signed;
        tampered.cta_label = "Free Prize".to_owned();
        std::fs::write(&cache, serde_json::to_vec(&tampered).unwrap()).unwrap();
        assert!(load_verified_cache(&cache, &pk_hex, now).is_err(), "tampered disk cache must be rejected");

        let config = SponsorConfig::for_tests(None, Some(&pk_hex));
        let state = SponsorState::new(config, Some(cache.clone()), Wake::none());
        assert!(state.is_fallback(), "tampered disk cache must fall back to built-in notice");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ui_sponsor_bar_hides_in_fullscreen_and_read_mode_and_has_accessible_cta() {
        let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).build_eframe(|cc| {
            crate::PdfCraftApp::install_runtime(&cc.egui_ctx);
            let mut app = crate::PdfCraftApp::for_unit_tests();
            app.set_option(&egui::Context::default(), "language", "en").ok();
            app
        });
        h.run_steps(4);

        let cta = h.get_by_role_and_label(Role::Button, "View Source");
        assert!(cta.rect().bottom() <= 800.0 && cta.rect().top() >= 760.0, "sponsor bar sits at bottom: {:?}", cta.rect());
        assert!(h.query_by_label("Close sponsor").is_none(), "no close/dismiss button exists");

        // Clicking CTA queues the fallback URL cleanly.
        cta.click();
        h.run_steps(1);
        assert!(h.state().sponsor.is_fallback());

        // Switching to Read mode hides the sponsor bar.
        h.state_mut().mode = crate::Mode::Read;
        h.run_steps(2);
        assert!(h.query_by_role_and_label(Role::Button, "View Source").is_none(), "hidden in read mode");

        // Switching back to AllTools shows it again, and F11 / FullScreenWithMenuBar hides it.
        h.state_mut().mode = crate::Mode::AllTools;
        h.run_steps(2);
        assert!(h.query_by_role_and_label(Role::Button, "View Source").is_some());

        h.state_mut().toggle_full_screen_with_menu_bar();
        h.run_steps(2);
        assert!(h.query_by_role_and_label(Role::Button, "View Source").is_none(), "hidden in F11 presentation mode");

        // Leaving presentation mode restores the bar.
        h.state_mut().toggle_full_screen_with_menu_bar();
        h.run_steps(2);
        assert!(h.query_by_role_and_label(Role::Button, "View Source").is_some(), "bar returns after presentation mode");

        // Verify Thai fallback translations directly (always works even without external craft-i18n).
        let th = crate::i18n::fixture_lang("th", "");
        assert_eq!(crate::i18n::tr(th, "Open Source"), "โอเพนซอร์ส");
        assert_eq!(crate::i18n::tr(th, "View Source"), "ดูซอร์สโค้ด");
        if crate::i18n::catalogs_embedded() {
            h.state_mut().set_option(&egui::Context::default(), "language", "th").ok();
            h.run_steps(2);
            assert!(h.query_by_role_and_label(Role::Button, "ดูซอร์สโค้ด").is_some(), "Thai fallback CTA renders");
        }

        // Applying a verified signed manifest updates the UI bar to show the signed sponsor.
        let (sk, pk_hex) = test_keypair();
        let now = DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap().with_timezone(&Utc);
        let signed = sign_manifest(&sk, sample_manifest(Some("2099-01-01T00:00:00Z")));
        let signed_json = serde_json::to_string(&signed).unwrap();
        h.state_mut().sponsor.apply_verified_json_for_tests(&signed_json, &pk_hex, now).unwrap();
        assert_eq!(h.state().sponsor.active_manifest(), Some(&signed));
        h.run_steps(2);
        assert!(h.query_by_role_and_label(Role::Button, "Visit Sponsor").is_some(), "signed sponsor CTA renders");
        assert!(h.query_by_label_contains("Example Open Source Sponsor").is_some(), "signed sponsor title renders");
    }
}
