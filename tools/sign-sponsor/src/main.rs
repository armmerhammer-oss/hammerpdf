//! Ed25519 key generation, signing, and verification CLI for HammerPDF's remote sponsor manifest.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const MANIFEST_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MAX_URL_LEN: usize = 512;
const SIGNING_DOMAIN: &[u8] = b"HAMMERPDF_SPONSOR_V1\0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct SponsorManifest {
    version: u32,
    id: String,
    title: String,
    subtitle: String,
    cta_label: String,
    url: String,
    badge: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expires_at: Option<String>,
    #[serde(default)]
    signature_hex: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Keygen { out_dir: PathBuf, force: bool },
    Sign { key_path: PathBuf, input_path: PathBuf, output_path: PathBuf, verify: bool },
    Verify { pubkey_path: PathBuf, input_path: PathBuf },
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = run(&args) {
        eprintln!("error: {err}");
        eprintln!();
        print_usage();
        std::process::exit(1);
    }
}

fn print_usage() {
    eprintln!("Usage:");
    eprintln!("  sign-sponsor keygen --out-dir <DIR> [--force]");
    eprintln!("  sign-sponsor sign --key <PRIV.HEX> --in <SPONSOR.JSON> --out <SIGNED.JSON> [--verify]");
    eprintln!("  sign-sponsor verify --pubkey <PUB.HEX> --in <SIGNED.JSON>");
}

fn run(args: &[String]) -> Result<(), String> {
    match parse_args(args)? {
        Command::Keygen { out_dir, force } => cmd_keygen(&out_dir, force),
        Command::Sign { key_path, input_path, output_path, verify } => cmd_sign(&key_path, &input_path, &output_path, verify),
        Command::Verify { pubkey_path, input_path } => cmd_verify(&pubkey_path, &input_path),
    }
}

fn take_value(args: &[String], index: &mut usize, flag: &str) -> Result<String, String> {
    let next = index.checked_add(1).ok_or_else(|| format!("argument overflow near {flag}"))?;
    let val = args.get(next).ok_or_else(|| format!("missing value for {flag}"))?;
    *index = next;
    Ok(val.clone())
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    let sub = args.first().map(String::as_str).ok_or_else(|| "missing subcommand".to_owned())?;
    match sub {
        "keygen" => parse_keygen(&args[1..]),
        "sign" => parse_sign(&args[1..]),
        "verify" => parse_verify(&args[1..]),
        other => Err(format!("unknown subcommand `{other}`")),
    }
}

fn parse_keygen(args: &[String]) -> Result<Command, String> {
    let mut out_dir: Option<PathBuf> = None;
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out-dir" => out_dir = Some(PathBuf::from(take_value(args, &mut i, "--out-dir")?)),
            "--force" => force = true,
            flag => return Err(format!("unknown flag `{flag}` for keygen")),
        }
        i += 1;
    }
    Ok(Command::Keygen { out_dir: out_dir.ok_or_else(|| "keygen requires --out-dir <DIR>".to_owned())?, force })
}

fn parse_sign(args: &[String]) -> Result<Command, String> {
    let mut key_path: Option<PathBuf> = None;
    let mut input_path: Option<PathBuf> = None;
    let mut output_path: Option<PathBuf> = None;
    let mut verify = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--key" => key_path = Some(PathBuf::from(take_value(args, &mut i, "--key")?)),
            "--in" => input_path = Some(PathBuf::from(take_value(args, &mut i, "--in")?)),
            "--out" => output_path = Some(PathBuf::from(take_value(args, &mut i, "--out")?)),
            "--verify" => verify = true,
            flag => return Err(format!("unknown flag `{flag}` for sign")),
        }
        i += 1;
    }
    Ok(Command::Sign {
        key_path: key_path.ok_or_else(|| "sign requires --key <PRIV.HEX>".to_owned())?,
        input_path: input_path.ok_or_else(|| "sign requires --in <SPONSOR.JSON>".to_owned())?,
        output_path: output_path.ok_or_else(|| "sign requires --out <SIGNED.JSON>".to_owned())?,
        verify,
    })
}

fn parse_verify(args: &[String]) -> Result<Command, String> {
    let mut pubkey_path: Option<PathBuf> = None;
    let mut input_path: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pubkey" => pubkey_path = Some(PathBuf::from(take_value(args, &mut i, "--pubkey")?)),
            "--in" => input_path = Some(PathBuf::from(take_value(args, &mut i, "--in")?)),
            flag => return Err(format!("unknown flag `{flag}` for verify")),
        }
        i += 1;
    }
    Ok(Command::Verify {
        pubkey_path: pubkey_path.ok_or_else(|| "verify requires --pubkey <PUB.HEX>".to_owned())?,
        input_path: input_path.ok_or_else(|| "verify requires --in <SIGNED.JSON>".to_owned())?,
    })
}

fn cmd_keygen(out_dir: &Path, force: bool) -> Result<(), String> {
    let priv_path = out_dir.join("sponsor-private.hex");
    let pub_path = out_dir.join("sponsor-public.hex");
    if !force && (priv_path.exists() || pub_path.exists()) {
        return Err(format!("refusing to overwrite existing key files in {} (pass --force to replace)", out_dir.display()));
    }
    fs::create_dir_all(out_dir).map_err(|e| format!("creating {}: {e}", out_dir.display()))?;

    let mut secret = Zeroizing::new([0u8; 32]);
    getrandom::fill(secret.as_mut()).map_err(|e| format!("generating OS random key: {e}"))?;
    let signing_key = SigningKey::from_bytes(&secret);
    let pubkey_hex = encode_hex(&signing_key.verifying_key().to_bytes());
    let priv_hex = Zeroizing::new(format!("{}\n", encode_hex(secret.as_ref())));

    fs::write(&priv_path, priv_hex.as_bytes()).map_err(|e| format!("writing {}: {e}", priv_path.display()))?;
    fs::write(&pub_path, format!("{pubkey_hex}\n")).map_err(|e| format!("writing {}: {e}", pub_path.display()))?;

    println!("Generated Ed25519 sponsor keypair:");
    println!("  Private key (KEEP SECRET, never commit): {}", priv_path.display());
    println!("  Public key:                              {}", pub_path.display());
    println!("  HAMMERPDF_SPONSOR_PUBKEY={pubkey_hex}");
    Ok(())
}

fn cmd_sign(key_path: &Path, input_path: &Path, output_path: &Path, verify: bool) -> Result<(), String> {
    let key_hex = Zeroizing::new(fs::read_to_string(key_path).map_err(|e| format!("reading {}: {e}", key_path.display()))?);
    let secret = Zeroizing::new(decode_hex_exact::<32>(&key_hex)?);
    let signing_key = SigningKey::from_bytes(&secret);

    let input_bytes = read_capped(input_path)?;
    let mut manifest: SponsorManifest = serde_json::from_slice(&input_bytes).map_err(|e| format!("parsing {}: {e}", input_path.display()))?;
    validate_manifest(&manifest, now_utc())?;

    let payload = canonical_signing_bytes(&manifest);
    let sig: Signature = signing_key.sign(&payload);
    manifest.signature_hex = encode_hex(&sig.to_bytes());

    let serialized = serde_json::to_string_pretty(&manifest).map_err(|e| format!("serializing manifest: {e}"))? + "\n";
    if serialized.len() > MAX_MANIFEST_BYTES {
        return Err("signed manifest exceeds 64 KiB cap".to_owned());
    }

    if verify {
        let verifying_key = signing_key.verifying_key();
        verify_manifest_bytes(serialized.as_bytes(), &verifying_key, now_utc())?;
    }

    if let Some(parent) = output_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("creating {}: {e}", parent.display()))?;
    }
    fs::write(output_path, serialized.as_bytes()).map_err(|e| format!("writing {}: {e}", output_path.display()))?;
    println!("Signed {} -> {}{}", input_path.display(), output_path.display(), if verify { " (verified)" } else { "" });
    Ok(())
}

fn cmd_verify(pubkey_path: &Path, input_path: &Path) -> Result<(), String> {
    let pub_hex = fs::read_to_string(pubkey_path).map_err(|e| format!("reading {}: {e}", pubkey_path.display()))?;
    let pub_bytes = decode_hex_exact::<32>(&pub_hex)?;
    let verifying_key = VerifyingKey::from_bytes(&pub_bytes).map_err(|_| "invalid Ed25519 public key".to_owned())?;
    let input_bytes = read_capped(input_path)?;
    let manifest = verify_manifest_bytes(&input_bytes, &verifying_key, now_utc())?;
    println!("OK: verified sponsor manifest `{}` ({})", manifest.id, manifest.url);
    Ok(())
}

fn read_capped(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read as _;
    let file = fs::File::open(path).map_err(|e| format!("opening {}: {e}", path.display()))?;
    if let Ok(meta) = file.metadata()
        && meta.len() > MAX_MANIFEST_BYTES as u64
    {
        return Err(format!("{} exceeds {MAX_MANIFEST_BYTES} byte limit", path.display()));
    }
    let mut bytes = Vec::new();
    file.take((MAX_MANIFEST_BYTES as u64).saturating_add(1)).read_to_end(&mut bytes).map_err(|e| format!("reading {}: {e}", path.display()))?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(format!("{} exceeds {MAX_MANIFEST_BYTES} byte limit", path.display()));
    }
    Ok(bytes)
}

fn verify_manifest_bytes(bytes: &[u8], verifying_key: &VerifyingKey, now: DateTime<Utc>) -> Result<SponsorManifest, String> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(format!("manifest exceeds {MAX_MANIFEST_BYTES} byte limit"));
    }
    let manifest: SponsorManifest = serde_json::from_slice(bytes).map_err(|e| format!("invalid manifest JSON: {e}"))?;
    validate_manifest(&manifest, now)?;
    let sig_bytes = decode_hex_exact::<64>(&manifest.signature_hex)?;
    let signature = Signature::from_bytes(&sig_bytes);
    let payload = canonical_signing_bytes(&manifest);
    verifying_key.verify_strict(&payload, &signature).map_err(|_| "Ed25519 signature verification failed".to_owned())?;
    Ok(manifest)
}

fn now_utc() -> DateTime<Utc> {
    DateTime::<Utc>::from(std::time::SystemTime::now())
}

fn canonical_signing_bytes(manifest: &SponsorManifest) -> Vec<u8> {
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

fn validate_manifest(manifest: &SponsorManifest, now: DateTime<Utc>) -> Result<(), String> {
    if manifest.version != MANIFEST_VERSION {
        return Err(format!("unsupported version {} (expected {MANIFEST_VERSION})", manifest.version));
    }
    validate_text_field("id", &manifest.id, false, 128)?;
    validate_text_field("title", &manifest.title, false, 160)?;
    validate_text_field("subtitle", &manifest.subtitle, true, 240)?;
    validate_text_field("cta_label", &manifest.cta_label, false, 64)?;
    validate_text_field("badge", &manifest.badge, false, 48)?;
    validate_https_url(&manifest.url)?;
    if let Some(raw) = manifest.expires_at.as_deref() {
        let parsed = DateTime::parse_from_rfc3339(raw.trim()).map_err(|e| format!("invalid expires_at RFC 3339 timestamp: {e}"))?;
        if parsed.with_timezone(&Utc) <= now {
            return Err("manifest expires_at is already in the past".to_owned());
        }
    }
    Ok(())
}

fn validate_text_field(name: &str, value: &str, allow_empty: bool, max_chars: usize) -> Result<(), String> {
    if !allow_empty && value.trim().is_empty() {
        return Err(format!("field `{name}` must not be empty"));
    }
    if value.chars().count() > max_chars {
        return Err(format!("field `{name}` exceeds {max_chars} characters"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("field `{name}` contains control characters"));
    }
    Ok(())
}

fn validate_https_url(url: &str) -> Result<(), String> {
    if url.is_empty() || url.len() > MAX_URL_LEN {
        return Err(format!("URL must be 1..={MAX_URL_LEN} bytes"));
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("URL must start with https://".to_owned());
    };
    if url.chars().any(is_disallowed_url_char) {
        return Err("URL contains whitespace, control, or hidden characters".to_owned());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err("URL authority is missing or contains userinfo".to_owned());
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if host.is_empty() || host.starts_with('.') || host.ends_with('.') || host.contains("..") || host.contains(':') {
        return Err("URL host is invalid".to_owned());
    }
    if let Some(p) = port {
        let valid_port = !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n > 0);
        if !valid_port {
            return Err("URL port is invalid".to_owned());
        }
    }
    Ok(())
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

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex_exact<const N: usize>(hex: &str) -> Result<[u8; N], String> {
    let s = hex.trim();
    if s.len() != N * 2 {
        return Err(format!("expected {} hex characters, got {}", N * 2, s.len()));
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

fn hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("invalid hex character".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hammerpdf_sign_sponsor_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn keygen_sign_and_verify_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("round_trip");
        cmd_keygen(&dir, false)?;
        let priv_path = dir.join("sponsor-private.hex");
        let pub_path = dir.join("sponsor-public.hex");
        assert!(priv_path.exists());
        assert!(pub_path.exists());

        // Refuses overwrite without --force.
        assert!(cmd_keygen(&dir, false).is_err());

        let unsigned_path = dir.join("sponsor.json");
        let signed_path = dir.join("signed.json");
        let unsigned = serde_json::json!({
            "version": 1,
            "id": "sponsor-test-1",
            "title": "Acme Open Source Fund",
            "subtitle": "Backing Thai PDF & OCR tools",
            "cta_label": "Learn More",
            "url": "https://example.org/acme",
            "badge": "Sponsor",
            "expires_at": "2099-01-01T00:00:00Z"
        });
        fs::write(&unsigned_path, serde_json::to_vec_pretty(&unsigned)?)?;

        cmd_sign(&priv_path, &unsigned_path, &signed_path, true)?;
        cmd_verify(&pub_path, &signed_path)?;

        // Tampering with signed JSON fails verification.
        let signed_text = fs::read_to_string(&signed_path)?;
        let tampered_text = signed_text.replace("Acme Open Source Fund", "Tampered Fund");
        let tampered_path = dir.join("tampered.json");
        fs::write(&tampered_path, tampered_text)?;
        assert!(cmd_verify(&pub_path, &tampered_path).is_err());

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn sign_rejects_non_https_and_expired_manifests() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("rejects");
        cmd_keygen(&dir, false)?;
        let priv_path = dir.join("sponsor-private.hex");
        let out_path = dir.join("out.json");

        for (bad_url, expires) in [
            ("http://example.org", "2099-01-01T00:00:00Z"),
            ("javascript:alert(1)", "2099-01-01T00:00:00Z"),
            ("https://example.org/ok", "2020-01-01T00:00:00Z"),
        ] {
            let input_path = dir.join("bad.json");
            let doc = serde_json::json!({
                "version": 1,
                "id": "bad",
                "title": "Bad",
                "subtitle": "Bad",
                "cta_label": "Open",
                "url": bad_url,
                "badge": "Sponsor",
                "expires_at": expires
            });
            fs::write(&input_path, serde_json::to_vec(&doc)?)?;
            assert!(cmd_sign(&priv_path, &input_path, &out_path, true).is_err());
        }

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }
}
