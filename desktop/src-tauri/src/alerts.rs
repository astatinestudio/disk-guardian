//! What an alert can do besides showing up in the window: a desktop notification, a sound
//! and an e-mail. Which event triggers what is decided by the UI (ui/js/alerts.js), which
//! has the analysed disks; these are the actions it calls.
//!
//! The SMTP password is not kept in settings.json: it is stored next to it, encrypted for
//! the signed-in user with DPAPI on Windows, and readable by the user only elsewhere.

use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use lettre::message::{header::ContentType, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{Message, SmtpTransport, Transport};

// ------------------------------------------------------------------ notification + sound

pub fn notify(app: &tauri::AppHandle, title: &str, body: &str) -> Result<(), String> {
    use tauri_plugin_notification::NotificationExt;
    app.notification().builder().title(title).body(body).show().map_err(|e| e.to_string())
}

/// A system sound: "critical" (error) or anything else (warning). Returns at once.
pub fn sound(level: &str) {
    let critical = level == "critical";
    #[cfg(windows)]
    {
        use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
        let alias: Vec<u16> = if critical { "SystemHand" } else { "SystemExclamation" }.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { PlaySoundW(alias.as_ptr(), std::ptr::null_mut(), SND_ALIAS | SND_ASYNC | SND_NODEFAULT) };
    }
    #[cfg(target_os = "macos")]
    {
        let file = if critical { "/System/Library/Sounds/Basso.aiff" } else { "/System/Library/Sounds/Sosumi.aiff" };
        let _ = std::process::Command::new("afplay").arg(file).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use std::process::{Command, Stdio};
        let id = if critical { "dialog-error" } else { "dialog-warning" };
        let quiet = |c: &mut Command| c.stdout(Stdio::null()).stderr(Stdio::null()).spawn().is_ok();
        if !quiet(Command::new("canberra-gtk-play").args(["-i", id])) {
            let _ = quiet(Command::new("paplay").arg(format!("/usr/share/sounds/freedesktop/stereo/{id}.oga")));
        }
    }
}

// ------------------------------------------------------------------ SMTP password

fn secret_path(config_dir: &PathBuf) -> PathBuf {
    config_dir.join("smtp-password.bin")
}

#[cfg(windows)]
fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    use std::ptr::{null, null_mut};
    let ok = unsafe {
        if protect {
            CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
    };
    if ok == 0 || out.pbData.is_null() {
        return None;
    }
    let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
    unsafe { LocalFree(out.pbData as _) };
    Some(v)
}

pub fn set_password(config_dir: &PathBuf, password: &str) -> Result<(), String> {
    let path = secret_path(config_dir);
    if password.is_empty() {
        let _ = fs::remove_file(&path);
        return Ok(());
    }
    let _ = fs::create_dir_all(config_dir);
    #[cfg(windows)]
    let bytes = dpapi(password.as_bytes(), true).ok_or("could not encrypt the password")?;
    #[cfg(not(windows))]
    let bytes = password.as_bytes().to_vec();
    fs::write(&path, bytes).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub fn password(config_dir: &PathBuf) -> Option<String> {
    let bytes = fs::read(secret_path(config_dir)).ok()?;
    #[cfg(windows)]
    let bytes = dpapi(&bytes, false)?;
    String::from_utf8(bytes).ok()
}

pub fn has_password(config_dir: &PathBuf) -> bool {
    secret_path(config_dir).is_file()
}

// ------------------------------------------------------------------ e-mail

fn addresses(v: &Value) -> Result<Vec<Mailbox>, String> {
    v.as_str().unwrap_or("").split([',', ';']).map(str::trim).filter(|s| !s.is_empty())
        .map(|s| s.parse::<Mailbox>().map_err(|e| format!("{s}: {e}")))
        .collect()
}

/// Sends one message with the SMTP settings of `settings` ("email-*" keys).
pub fn send_email(settings: &Value, password: Option<String>, subject: &str, text: &str, html: &str) -> Result<(), String> {
    let s = |k: &str| settings[k].as_str().unwrap_or("").trim().to_string();
    let host = s("email-server");
    if host.is_empty() {
        return Err("SMTP server is not set".into());
    }
    let from_addr = s("email-from");
    let from_addr = if from_addr.is_empty() { s("email-user") } else { from_addr };
    let name = s("email-name");
    let from = Mailbox::new(Some(if name.is_empty() { "Disk Guardian".into() } else { name }),
        from_addr.parse().map_err(|e| format!("{from_addr}: {e}"))?);
    let to = addresses(&settings["email-to"])?;
    if to.is_empty() {
        return Err("Recipient is not set".into());
    }
    let mut b = Message::builder().from(from).subject(subject);
    for m in to {
        b = b.to(m);
    }
    for m in addresses(&settings["email-cc"])? {
        b = b.cc(m);
    }
    for m in addresses(&settings["email-bcc"])? {
        b = b.bcc(m);
    }
    let msg = b.multipart(MultiPart::alternative()
        .singlepart(SinglePart::builder().header(ContentType::TEXT_PLAIN).body(text.to_string()))
        .singlepart(SinglePart::builder().header(ContentType::TEXT_HTML).body(html.to_string())))
        .map_err(|e| e.to_string())?;

    let security = s("email-security");
    let port = settings["email-port"].as_u64().filter(|p| *p > 0 && *p < 65536)
        .unwrap_or(match security.as_str() { "ssl" => 465, "none" => 25, _ => 587 }) as u16;
    let mut t = match security.as_str() {
        "ssl" => SmtpTransport::relay(&host),
        "none" => Ok(SmtpTransport::builder_dangerous(&host)),
        _ => SmtpTransport::starttls_relay(&host),
    }.map_err(|e| e.to_string())?.port(port).timeout(Some(Duration::from_secs(25)));
    let user = s("email-user");
    if !user.is_empty() {
        t = t.credentials(Credentials::new(user, password.unwrap_or_default()));
    }
    t.build().send(&msg).map(|_| ()).map_err(|e| {
        // lettre's errors nest the reason; show all of it
        let mut text = e.to_string();
        let mut src = std::error::Error::source(&e);
        while let Some(s) = src {
            text.push_str(&format!(": {s}"));
            src = s.source();
        }
        text
    })
}
