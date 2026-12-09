//! `croft login`, `croft logout`, and `croft status`: OAuth 2.0 Device Flow
//! authentication, local E2E Vault Passphrase derivation, and machine key
//! registration.

use std::io::{BufRead, Write};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::cloud::config::{
    CloudConfig, DEFAULT_SERVER_URL, config_path, daemon_lock_path, default_machine_name, load,
    remove_from, save, validate_server_url,
};
use crate::cloud::crypto::{compute_machine_attest, derive_vault_key, generate_ed25519_keypair};
use crate::cloud::daemon::{
    ensure_daemon_running_sync, is_daemon_running, stop_daemon_and_wait,
    stop_daemon_at_lock_and_wait,
};

#[derive(Debug, Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_url: String,
    #[serde(default = "default_interval")]
    interval: u64,
    #[serde(default = "default_expires")]
    expires_in: u64,
}

fn default_interval() -> u64 {
    2
}

fn default_expires() -> u64 {
    600
}

#[derive(Debug, Deserialize)]
struct DeviceTokenResponse {
    status: String,
    #[serde(default)]
    user_handle: Option<String>,
    #[serde(default)]
    vault_salt_b64: Option<String>,
    #[serde(default)]
    machine_id: Option<String>,
    #[serde(default)]
    device_token: Option<String>,
}

#[derive(Debug, Serialize)]
struct RegisterMachineRequest<'a> {
    machine_id: &'a str,
    machine_name: &'a str,
    os: &'static str,
    arch: &'static str,
    ed25519_pub_b64: &'a str,
    machine_attest_b64: &'a str,
}

fn post_json<T: Serialize>(
    agent: &ureq::Agent,
    url: &str,
    bearer: Option<&str>,
    body: &T,
) -> Result<ureq::http::Response<ureq::Body>> {
    let payload = serde_json::to_string(body)?;
    let mut req = agent.post(url).header("Content-Type", "application/json");
    if let Some(tok) = bearer {
        req = req.header("Authorization", &format!("Bearer {tok}"));
    }
    req.send(&payload)
        .map_err(|e| anyhow::anyhow!("POST {url}: {}", crate::net::describe(&e)))
}

fn read_json<T: for<'de> Deserialize<'de>>(
    mut resp: ureq::http::Response<ureq::Body>,
    what: &str,
) -> Result<T> {
    let raw = resp
        .body_mut()
        .read_to_string()
        .with_context(|| format!("reading {what}"))?;
    serde_json::from_str(&raw).with_context(|| format!("parsing {what}"))
}

/// Interactive `croft login` command.
pub fn login(
    server: Option<String>,
    machine_name: Option<String>,
    passphrase: Option<String>,
    auto_host: bool,
) -> Result<()> {
    let server_url = server
        .or_else(|| {
            std::env::var("CROFT_CLOUD_URL")
                .ok()
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| DEFAULT_SERVER_URL.to_string())
        .trim_end_matches('/')
        .to_string();
    validate_server_url(&server_url)?;
    let machine_name = machine_name.unwrap_or_else(default_machine_name);

    let agent = crate::net::builder(&server_url)
        .timeout(Duration::from_secs(15))
        .build();

    // 1. Request a device code.
    let code_url = format!("{server_url}/api/device/code");
    let resp = post_json(
        &agent,
        &code_url,
        None,
        &serde_json::json!({
            "machine_name": machine_name,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
        }),
    )?;
    let dc: DeviceCodeResponse = read_json(resp, "device code response")?;

    println!("To sign in this machine ({machine_name}):");
    println!("  1. Open: {}", dc.verification_url);
    println!("  2. Enter code: {}", dc.user_code);
    println!("Waiting for approval...");

    // 2. Poll until approved or expired.
    let token_url = format!("{server_url}/api/device/token");
    let deadline = Instant::now() + Duration::from_secs(dc.expires_in.max(30));
    let interval = Duration::from_secs(dc.interval.max(1));
    let approved = loop {
        if Instant::now() >= deadline {
            bail!("login timed out waiting for browser approval");
        }
        std::thread::sleep(interval);
        let resp = post_json(
            &agent,
            &token_url,
            None,
            &serde_json::json!({ "device_code": dc.device_code }),
        )?;
        let tok: DeviceTokenResponse = read_json(resp, "device token response")?;
        match tok.status.as_str() {
            "pending" => continue,
            "approved" => break tok,
            "expired" => bail!("device code expired; run `croft login` again"),
            "denied" => bail!("login was denied"),
            other => bail!("unexpected login status: {other}"),
        }
    };

    let user_handle = approved.user_handle.context("missing user_handle")?;
    let vault_salt_b64 = approved.vault_salt_b64.context("missing vault_salt_b64")?;
    let machine_id = approved.machine_id.context("missing machine_id")?;
    let device_token = approved.device_token.context("missing device_token")?;
    let vault_salt = base64::engine::general_purpose::STANDARD
        .decode(&vault_salt_b64)
        .context("decoding vault_salt_b64")?;

    // 3. Derive local User Vault Key (never leaves this device).
    let passphrase = match passphrase.or_else(|| {
        std::env::var("CROFT_VAULT_PASSPHRASE")
            .ok()
            .filter(|s| !s.is_empty())
    }) {
        Some(p) => p,
        None => prompt_passphrase("Enter your Croft Vault Passphrase (never sent to server): ")?,
    };
    if passphrase.len() < 8 {
        bail!("vault passphrase must be at least 8 characters");
    }
    println!("Deriving local E2E encryption key...");
    let uvk = derive_vault_key(&passphrase, &vault_salt);
    let (ed25519_pkcs8, ed25519_pub) = generate_ed25519_keypair()?;
    let attest = compute_machine_attest(&uvk, &machine_id, &ed25519_pub);

    let ed25519_pkcs8_b64 = base64::engine::general_purpose::STANDARD.encode(&ed25519_pkcs8);
    let ed25519_pub_b64 = base64::engine::general_purpose::STANDARD.encode(ed25519_pub);
    let vault_key_b64 = base64::engine::general_purpose::STANDARD.encode(uvk);
    let machine_attest_b64 = base64::engine::general_purpose::STANDARD.encode(attest);

    // 4. Register this machine's public Ed25519 identity + HMAC attestation.
    let reg_url = format!("{server_url}/api/machines/register");
    let _ = post_json(
        &agent,
        &reg_url,
        Some(&device_token),
        &RegisterMachineRequest {
            machine_id: &machine_id,
            machine_name: &machine_name,
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            ed25519_pub_b64: &ed25519_pub_b64,
            machine_attest_b64: &machine_attest_b64,
        },
    )?;

    let cfg = CloudConfig {
        server_url: server_url.clone(),
        user_handle: user_handle.clone(),
        machine_id: machine_id.clone(),
        machine_name: machine_name.clone(),
        device_token,
        ed25519_pkcs8_b64,
        ed25519_pub_b64,
        vault_salt_b64,
        vault_key_b64,
        machine_attest_b64,
        auto_host,
        persist_on_close: false,
    };
    save(&cfg)?;

    // Restart daemon so it picks up fresh credentials, waiting cleanly for the
    // previous daemon to release its profile lock before spawning the new one.
    let stopped = stop_daemon_and_wait(Duration::from_secs(2));
    if stopped {
        ensure_daemon_running_sync();
    } else {
        eprintln!(
            "Warning: previous croft daemon did not exit in time; run `croft daemon` after stopping it."
        );
    }

    println!("Signed in as @{user_handle} on {machine_name} ({server_url}).");
    if auto_host {
        println!("Every new `croft` window will appear live in your dashboard.");
    }
    Ok(())
}

/// `croft logout`: revoke this machine on the server, stop daemon, delete local credentials.
pub fn logout() -> Result<()> {
    let Some(cfg) = load()? else {
        println!("Not logged in.");
        return Ok(());
    };
    let revoke_url = format!(
        "{}/api/machines/{}",
        cfg.server_url.trim_end_matches('/'),
        cfg.machine_id
    );
    let revoke_res = crate::net::builder(&revoke_url)
        .timeout(Duration::from_secs(5))
        .build()
        .delete(&revoke_url)
        .header("Authorization", &format!("Bearer {}", cfg.device_token))
        .call();
    // Capture the canonical daemon lock path BEFORE removing the config file
    // (which may be a symlink whose target can no longer be resolved once
    // unlinked), then delete credentials before stopping the daemon so a
    // concurrently starting daemon cannot reconnect after we finish.
    let cfg_path = config_path();
    let lock_path = daemon_lock_path();
    remove_from(&cfg_path)?;
    let stopped = stop_daemon_at_lock_and_wait(&lock_path, Duration::from_secs(2));
    if !stopped {
        eprintln!(
            "Warning: croft daemon did not stop within 2s; stop it manually to terminate any active relay connection."
        );
    }
    if let Err(e) = revoke_res {
        eprintln!(
            "Warning: could not revoke machine on {} ({}). Local credentials were removed; revoke \"{}\" in the dashboard.",
            cfg.server_url,
            crate::net::describe(&e),
            cfg.machine_name
        );
    } else if stopped {
        println!("Signed out {} from {}.", cfg.machine_name, cfg.server_url);
    }
    Ok(())
}

/// `croft status`: print current cloud login, daemon state, and local hosted instances.
pub fn status() -> Result<()> {
    let Some(cfg) = load()? else {
        println!("Not signed in. Run `croft login` to sync instances to your dashboard.");
        return Ok(());
    };
    let daemon = if is_daemon_running() {
        "running"
    } else {
        "stopped (start with `croft daemon`)"
    };
    println!("Account:   @{}", cfg.user_handle);
    println!("Server:    {}", cfg.server_url);
    println!("Machine:   {} ({})", cfg.machine_name, cfg.machine_id);
    println!("Auto-host: {}", if cfg.auto_host { "on" } else { "off" });
    println!("Daemon:    {daemon}");
    Ok(())
}

/// Read a passphrase from the terminal without echoing characters.
fn prompt_passphrase(prompt: &str) -> Result<String> {
    print!("{prompt}");
    std::io::stdout().flush()?;
    let tty = std::fs::OpenOptions::new().read(true).open("/dev/tty");
    if let Ok(tty) = tty {
        use std::os::unix::io::AsRawFd;
        let fd = tty.as_raw_fd();
        let mut orig: libc::termios = unsafe { std::mem::zeroed() };
        let have_tty = unsafe { libc::tcgetattr(fd, &mut orig) } == 0;
        if have_tty {
            let mut noecho = orig;
            noecho.c_lflag &= !libc::ECHO;
            unsafe { libc::tcsetattr(fd, libc::TCSANOW, &noecho) };
        }
        let mut line = String::new();
        let read_res = std::io::BufReader::new(&tty).read_line(&mut line);
        if have_tty {
            unsafe { libc::tcsetattr(fd, libc::TCSANOW, &orig) };
        }
        println!();
        read_res.context("reading vault passphrase")?;
        return Ok(line.trim_end_matches(['\r', '\n']).to_string());
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}
