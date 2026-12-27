use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use base64::Engine;
use sha2::{Digest, Sha256};
use url::Url;

use crate::client::FaroClient;
use crate::config::{
    DEFAULT_PROFILE, ProfileCredentials, load_store, mask_secret, normalize_gateway_url,
    resolve_auth, save_store,
};
use crate::error::{CliError, CliResult};

const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

pub struct LoginOptions {
    pub gateway_url: Option<String>,
    pub profile: String,
    pub device_name: Option<String>,
    pub no_browser: bool,
    pub with_key: bool,
    pub api_key: Option<String>,
}

pub fn generate_pkce_pair() -> CliResult<(String, String)> {
    let mut bytes = [0u8; 48];
    getrandom::fill(&mut bytes)
        .map_err(|err| CliError::new(format!("OS randomness error: {err}")))?;
    let verifier = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest);
    Ok((verifier, challenge))
}

fn generate_state() -> CliResult<String> {
    let mut bytes = [0u8; 18];
    getrandom::fill(&mut bytes)
        .map_err(|err| CliError::new(format!("OS randomness error: {err}")))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn detect_device_label(explicit: Option<&str>) -> String {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return raw.to_string();
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "workstation".to_string())
}

fn prompt_line(prompt: &str) -> CliResult<String> {
    let mut stderr = io::stderr();
    write!(stderr, "{prompt}")?;
    stderr.flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

pub fn run_login(opts: LoginOptions) -> CliResult<()> {
    let store = load_store()?;
    let profile = if opts.profile.trim().is_empty() {
        DEFAULT_PROFILE.to_string()
    } else {
        opts.profile.trim().to_string()
    };

    let raw_gateway = match opts.gateway_url {
        Some(url) if !url.trim().is_empty() => url,
        _ => match store.profiles.get(&profile) {
            Some(existing) => existing.gateway_url.clone(),
            None => prompt_line("Faro gateway URL (e.g. http://127.0.0.1:8080): ")?,
        },
    };
    let gateway_url = normalize_gateway_url(&raw_gateway)?;
    let client = FaroClient::new(15);

    if opts.with_key || opts.api_key.is_some() {
        return run_key_login(&client, &gateway_url, &profile, opts.api_key);
    }

    let (code_verifier, code_challenge) = generate_pkce_pair()?;
    let device = detect_device_label(opts.device_name.as_deref());

    let auth_code = if opts.no_browser {
        let auth_url = build_authorize_url(&gateway_url, &code_challenge, &device, None, None)?;
        eprintln!("Open this URL in your browser and approve this device:\n");
        eprintln!("  {auth_url}\n");
        let code = prompt_line("Paste the one-time authorization code: ")?;
        if code.is_empty() {
            return Err(CliError::new("authorization code cannot be empty"));
        }
        code
    } else {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|err| {
            CliError::new(format!("failed to bind local callback listener: {err}"))
        })?;
        let port = listener.local_addr()?.port();
        let callback_url = format!("http://127.0.0.1:{port}/callback");
        let state = generate_state()?;
        let auth_url = build_authorize_url(
            &gateway_url,
            &code_challenge,
            &device,
            Some(&callback_url),
            Some(&state),
        )?;

        eprintln!("Opening Faro console to authorize this device...");
        eprintln!("  {auth_url}");
        if let Err(err) = open::that(&auth_url) {
            eprintln!(
                "Could not launch browser automatically ({err}). Open the URL above manually."
            );
        }
        eprintln!("Waiting for approval on {callback_url} (timeout: 5m)...");
        wait_for_loopback_callback(listener, &state, CALLBACK_TIMEOUT)?
    };

    let exchanged = client.exchange_pkce_code(&gateway_url, &auth_code, &code_verifier)?;
    let mut store = load_store()?;
    store.active_profile = profile.clone();
    store.profiles.insert(
        profile.clone(),
        ProfileCredentials {
            gateway_url: gateway_url.clone(),
            api_key: exchanged.api_key.clone(),
            key_id: Some(exchanged.key_id),
            key_name: Some(exchanged.name.clone()),
            expires_at_ms: exchanged.expires_at_ms,
        },
    );
    let saved_path = save_store(&store)?;

    println!(
        "Signed in to {gateway_url} (profile: {profile}, key: {} / {})",
        exchanged.name,
        mask_secret(&exchanged.api_key)
    );
    println!("Credentials saved to {}", saved_path.display());
    Ok(())
}

fn run_key_login(
    client: &FaroClient,
    gateway_url: &str,
    profile: &str,
    explicit_key: Option<String>,
) -> CliResult<()> {
    let api_key = match explicit_key {
        Some(k) if !k.trim().is_empty() => k.trim().to_string(),
        _ => match std::env::var("FARO_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            Some(k) => k.trim().to_string(),
            None => prompt_line("Paste your Faro client API key: ")?,
        },
    };
    if api_key.is_empty() {
        return Err(CliError::new("API key cannot be empty"));
    }
    let (bootstrap, elapsed_ms) = client.fetch_bootstrap(gateway_url, &api_key)?;
    let mut store = load_store()?;
    store.active_profile = profile.to_string();
    store.profiles.insert(
        profile.to_string(),
        ProfileCredentials {
            gateway_url: gateway_url.to_string(),
            api_key: api_key.clone(),
            key_id: (bootstrap.key.id > 0).then_some(bootstrap.key.id),
            key_name: Some(bootstrap.key.name.clone()),
            expires_at_ms: bootstrap.key.expires_at_ms,
        },
    );
    let saved_path = save_store(&store)?;
    println!(
        "Signed in to {gateway_url} (profile: {profile}, key: {} / {}, {} models, {elapsed_ms}ms)",
        bootstrap.key.name,
        mask_secret(&api_key),
        bootstrap.models.len()
    );
    println!("Credentials saved to {}", saved_path.display());
    Ok(())
}

pub fn build_authorize_url(
    gateway_url: &str,
    code_challenge: &str,
    device: &str,
    callback_url: Option<&str>,
    state: Option<&str>,
) -> CliResult<String> {
    let mut url = Url::parse(&format!("{}/cli-auth", gateway_url.trim_end_matches('/')))
        .map_err(|err| CliError::new(format!("failed to build auth URL: {err}")))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("code_challenge", code_challenge);
        pairs.append_pair("code_challenge_method", "S256");
        if !device.is_empty() {
            pairs.append_pair("device", device);
        }
        if let Some(cb) = callback_url {
            pairs.append_pair("callback_url", cb);
        }
        if let Some(st) = state {
            pairs.append_pair("state", st);
        }
    }
    Ok(url.to_string())
}

fn wait_for_loopback_callback(
    listener: TcpListener,
    expected_state: &str,
    timeout: Duration,
) -> CliResult<String> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;

    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(result) = handle_callback_connection(stream, expected_state)? {
                    return result;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(CliError::new(
                        "timed out waiting for browser approval; try again or pass --no-browser",
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                return Err(CliError::new(format!("callback listener error: {err}")));
            }
        }
    }
}

fn handle_callback_connection(
    mut stream: TcpStream,
    expected_state: &str,
) -> CliResult<Option<CliResult<String>>> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line)? == 0 {
        return Ok(None);
    }
    // Drain request headers cleanly up to blank line (bounded).
    let mut header_bytes = 0usize;
    let mut header_line = String::new();
    while header_bytes < 16 * 1024 {
        header_line.clear();
        let n = reader.read_line(&mut header_line)?;
        if n == 0 || header_line == "\r\n" || header_line == "\n" {
            break;
        }
        header_bytes += n;
    }

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    if method != "GET" {
        write_http_html(
            &mut stream,
            "405 Method Not Allowed",
            "Method not allowed",
            "Only GET callbacks are accepted.",
        );
        return Ok(None);
    }

    let parsed = match Url::parse(&format!("http://127.0.0.1{target}")) {
        Ok(url) => url,
        Err(_) => {
            write_http_html(
                &mut stream,
                "400 Bad Request",
                "Invalid callback request",
                "Malformed callback URL.",
            );
            return Ok(None);
        }
    };
    if parsed.path() != "/callback" && parsed.path() != "/cb" {
        write_http_html(&mut stream, "404 Not Found", "Not found", "Unknown path.");
        return Ok(None);
    }

    let mut code = None;
    let mut state = None;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "code" => code = Some(v.into_owned()),
            "state" => state = Some(v.into_owned()),
            _ => {}
        }
    }

    let Some(received_state) = state else {
        write_http_html(
            &mut stream,
            "400 Bad Request",
            "Authorization failed",
            "Missing state parameter.",
        );
        return Ok(Some(Err(CliError::new("callback missing state parameter"))));
    };
    if !constant_time_eq(received_state.as_bytes(), expected_state.as_bytes()) {
        write_http_html(
            &mut stream,
            "400 Bad Request",
            "Authorization failed",
            "State mismatch. Please retry `faro login`.",
        );
        return Ok(Some(Err(CliError::new(
            "callback state mismatch (possible CSRF); please retry `faro login`",
        ))));
    }

    let Some(received_code) = code.filter(|c| !c.trim().is_empty()) else {
        write_http_html(
            &mut stream,
            "400 Bad Request",
            "Authorization failed",
            "Missing authorization code.",
        );
        return Ok(Some(Err(CliError::new(
            "callback missing authorization code",
        ))));
    };

    write_http_html(
        &mut stream,
        "200 OK",
        "Faro CLI Authorized",
        "Authorization succeeded. You can close this tab and return to your terminal.",
    );
    let _ = stream.flush();
    // Drain any trailing bytes gently so browsers don't see RST.
    let mut sink = [0u8; 64];
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let _ = stream.read(&mut sink);

    Ok(Some(Ok(received_code)))
}

fn write_http_html(stream: &mut TcpStream, status: &str, title: &str, body_text: &str) {
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title>\
         <style>body{{font-family:system-ui,sans-serif;background:#0e2037;color:#e7f4ff;\
         display:grid;place-items:center;min-height:100vh;margin:0;}}\
         main{{background:#152c4a;border:1px solid #274463;border-radius:12px;padding:28px 32px;max-width:440px;}}\
         h1{{margin:0 0 10px;font-size:20px;color:#66ddff;}}p{{margin:0;line-height:1.5;}}</style>\
         </head><body><main><h1>{title}</h1><p>{body_text}</p></main></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Referrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\n\
         Connection: close\r\n\r\n{html}",
        html.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

pub fn run_logout(profile: Option<&str>) -> CliResult<()> {
    let mut store = load_store()?;
    let target = profile
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| store.active_profile.clone());

    if store.profiles.remove(&target).is_none() {
        return Err(CliError::new(format!(
            "profile '{target}' is not signed in"
        )));
    }
    if store.active_profile == target {
        store.active_profile = store
            .profiles
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| DEFAULT_PROFILE.to_string());
    }
    save_store(&store)?;
    println!("Removed credentials for profile '{target}'.");
    Ok(())
}

pub fn run_auth_use(profile: &str) -> CliResult<()> {
    let target = profile.trim();
    let mut store = load_store()?;
    if !store.profiles.contains_key(target) {
        let available: Vec<&str> = store.profiles.keys().map(String::as_str).collect();
        return Err(CliError::new(format!(
            "profile '{target}' not found (available: {})",
            if available.is_empty() {
                "none".to_string()
            } else {
                available.join(", ")
            }
        )));
    }
    store.active_profile = target.to_string();
    save_store(&store)?;
    println!("Switched active Faro profile to '{target}'.");
    Ok(())
}

pub fn run_auth_token(profile: Option<&str>, gateway: Option<&str>) -> CliResult<()> {
    let auth = resolve_auth(profile, gateway)?;
    print!("{}", auth.api_key);
    io::stdout().flush()?;
    Ok(())
}

pub fn run_auth_status(
    profile: Option<&str>,
    gateway: Option<&str>,
    json_out: bool,
) -> CliResult<()> {
    let auth = resolve_auth(profile, gateway)?;
    let client = FaroClient::new(10);
    let live = client.fetch_bootstrap(&auth.gateway_url, &auth.api_key);

    if json_out {
        let payload = match live {
            Ok((info, latency_ms)) => serde_json::json!({
                "authenticated": true,
                "profile": auth.profile_name,
                "from_env": auth.from_env,
                "gateway_url": auth.gateway_url,
                "api_key_masked": mask_secret(&auth.api_key),
                "latency_ms": latency_ms,
                "server_version": info.server_version,
                "key": info.key,
                "model_count": info.models.len(),
            }),
            Err(err) => serde_json::json!({
                "authenticated": false,
                "profile": auth.profile_name,
                "from_env": auth.from_env,
                "gateway_url": auth.gateway_url,
                "api_key_masked": mask_secret(&auth.api_key),
                "error": err.message,
            }),
        };
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("Profile:     {}", auth.profile_name);
    println!("Gateway:     {}", auth.gateway_url);
    println!("API Key:     {}", mask_secret(&auth.api_key));
    if let Some(name) = &auth.key_name {
        println!("Key Name:    {name}");
    }
    match live {
        Ok((info, latency_ms)) => {
            println!(
                "Status:      connected ({latency_ms}ms, server {})",
                info.server_version
            );
            println!("Models:      {} authorized", info.models.len());
            Ok(())
        }
        Err(err) => {
            println!("Status:      error ({})", err.message);
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_pair_is_valid_s256_and_callback_server_accepts_matching_state() {
        let (verifier, challenge) = generate_pkce_pair().unwrap();
        assert!(verifier.len() >= 43);
        assert_eq!(challenge.len(), 43);
        let recomputed =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
        assert_eq!(recomputed, challenge);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let expected_state = "state-abc-123";
        let server_thread = std::thread::spawn(move || {
            wait_for_loopback_callback(listener, expected_state, Duration::from_secs(5))
        });

        let mut client = TcpStream::connect(addr).unwrap();
        client
            .write_all(
                b"GET /callback?code=faro_auth_ok&state=state-abc-123 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .unwrap();
        let mut resp = String::new();
        let _ = client.read_to_string(&mut resp);
        assert!(resp.contains("200 OK"), "{resp}");
        assert!(resp.contains("Cache-Control: no-store"), "{resp}");

        let code = server_thread.join().unwrap().unwrap();
        assert_eq!(code, "faro_auth_ok");
    }
}
