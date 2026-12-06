//! `pao register-page`: a page on 127.0.0.1 where the user registers their own wallet as a
//! Flight builder at 5 bps. The page connects to the wallet (Phantom, Solflare or any Wallet
//! Standard wallet), this server builds and simulates the transaction for the connected key,
//! and the page offers signing only if the transaction passes [`pao::register::check`] and the
//! simulation. The wallet signs and sends; this process never sees a key and sends nothing.
//!
//! ```text
//! pao register-page [--port N]     # serve the page
//! pao register-page --check KEY    # print the review for KEY, without serving
//! ```

use std::collections::BTreeMap;
use std::time::Duration;

use pao::register::{Review, prepare, verify};
use pao::rpc::SolanaRpc;
use serde_json::{Value, json};
use solana_pubkey::Pubkey;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const PAGE: &str = include_str!("register_page.html");
const DEFAULT_PORT: u16 = 8399;
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 4 * 1024;
/// One connection is served at a time: an idle socket (a browser preconnect) is dropped after
/// this instead of stalling the next request.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const USAGE: &str = "usage: pao register-page [--port N] | pao register-page --check <PUBKEY>";

pub async fn run(mut args: Vec<String>) -> anyhow::Result<()> {
    let mut take = |flag: &str| -> anyhow::Result<Option<String>> {
        let Some(i) = args.iter().position(|a| a == flag) else {
            return Ok(None);
        };
        anyhow::ensure!(i + 1 < args.len(), "{flag} needs a value");
        let v = args.remove(i + 1);
        args.remove(i);
        Ok(Some(v))
    };
    let port = take("--port")?.map_or(Ok(DEFAULT_PORT), |p| p.parse())?;
    let check = take("--check")?.map(|k| k.parse::<Pubkey>()).transpose()?;
    anyhow::ensure!(args.is_empty(), "{USAGE}");
    let rpc = SolanaRpc::from_env();
    if let Some(key) = check {
        print!("{}", render(&prepare(&rpc, key).await?));
        return Ok(());
    }
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    println!("Register a Flight builder from your wallet: http://127.0.0.1:{port}");
    println!(
        "Only this machine can reach it. Nothing is sent from here: your wallet signs and sends."
    );
    loop {
        let (mut stream, _) = listener.accept().await?;
        let req = match tokio::time::timeout(READ_TIMEOUT, read_request(&mut stream)).await {
            Ok(Ok(req)) => req,
            Ok(Err(e)) => {
                eprintln!("bad request: {e:#}");
                let _ = error(&mut stream, 400, "bad request").await;
                continue;
            }
            Err(_) => continue,
        };
        if let Err(e) = serve(&mut stream, req, &rpc, port).await {
            eprintln!("request failed: {e:#}");
            let _ = error(&mut stream, 500, &format!("{e:#}")).await;
        }
    }
}

struct Request {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

async fn read_request(stream: &mut TcpStream) -> anyhow::Result<Request> {
    let mut buf = Vec::new();
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        anyhow::ensure!(buf.len() < MAX_HEAD, "request head too large");
        let mut chunk = [0u8; 2048];
        let n = stream.read(&mut chunk).await?;
        anyhow::ensure!(n > 0, "connection closed mid-request");
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = std::str::from_utf8(&buf[..head_end])?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let method = first.next().unwrap_or_default().to_string();
    let path = first.next().unwrap_or_default().to_string();
    let headers: BTreeMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let len: usize = headers.get("content-length").map_or(Ok(0), |l| l.parse())?;
    anyhow::ensure!(len <= MAX_BODY, "request body too large");
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let mut chunk = [0u8; 2048];
        let n = stream.read(&mut chunk).await?;
        anyhow::ensure!(n > 0, "connection closed mid-body");
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    Ok(Request {
        method,
        path,
        headers,
        body,
    })
}

async fn serve(
    stream: &mut TcpStream,
    req: Request,
    rpc: &SolanaRpc,
    port: u16,
) -> anyhow::Result<()> {
    eprintln!("{} {}", req.method, req.path);
    // Only pages served from this address may call it: refuses DNS rebinding (wrong Host) and
    // other sites posting from the same browser (wrong Origin).
    let host = format!("127.0.0.1:{port}");
    let origin = format!("http://{host}");
    if req.headers.get("host") != Some(&host)
        || (req.method == "POST" && req.headers.get("origin") != Some(&origin))
    {
        return error(
            stream,
            403,
            &format!("forbidden: open http://{host} (not localhost)"),
        )
        .await;
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => respond(stream, 200, "text/html; charset=utf-8", PAGE).await,
        ("POST", "/build") => {
            let body: Value = serde_json::from_slice(&req.body)?;
            let authority = key(&body, "authority")?;
            let review = prepare(rpc, authority).await?;
            eprintln!(
                "  built for {authority}: {}",
                if review.transaction.is_some() {
                    "offered for signing".to_string()
                } else {
                    format!("refused: {}", review.refusals.join("; "))
                }
            );
            respond(
                stream,
                200,
                "application/json",
                &serde_json::to_string(&review)?,
            )
            .await
        }
        ("POST", "/verify") => {
            let body: Value = serde_json::from_slice(&req.body)?;
            let authority = key(&body, "authority")?;
            let signature = body["signature"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("no signature"))?;
            let landed = verify(rpc, authority, signature, body["reviewed_out"].as_u64()).await?;
            respond(
                stream,
                200,
                "application/json",
                &serde_json::to_string(&landed)?,
            )
            .await
        }
        _ => error(stream, 404, "not found").await,
    }
}

fn key(body: &Value, field: &str) -> anyhow::Result<Pubkey> {
    Ok(body[field]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("no {field}"))?
        .parse()?)
}

async fn error(stream: &mut TcpStream, status: u16, message: &str) -> anyhow::Result<()> {
    respond(
        stream,
        status,
        "application/json",
        &json!({ "error": message }).to_string(),
    )
    .await
}

async fn respond(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> anyhow::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Frame-Options: DENY\r\n\
         Content-Security-Policy: frame-ancestors 'none'\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

fn sol(lamports: u64) -> String {
    format!("{lamports} lamports ({:.6} SOL)", lamports as f64 / 1e9)
}

/// The review as text, for `--check`.
fn render(r: &Review) -> String {
    let mut out = format!("wallet {}\n", r.authority);
    if let Some(b) = r.balance_before {
        out += &format!("  balance {}\n", sol(b));
    }
    out += &format!("  trader account (pda 0, sub 0) {}\n", r.trader_account);
    out += &format!("  builder_state {}\n", r.builder_state);
    if let Some(h) = &r.blockhash {
        out += &format!("  blockhash {h}\n");
    }
    out += "instructions:\n";
    for l in &r.instructions {
        out += &format!(
            "  {} ({}) {}: {}\n",
            l.program, l.program_id, l.name, l.detail
        );
    }
    out += "creates:\n";
    for c in &r.creates {
        out += &format!(
            "  {} {}: {} bytes, {} (rent-exempt minimum {})\n",
            c.name,
            c.address,
            c.bytes,
            sol(c.lamports),
            c.rent_exempt_minimum
                .map_or_else(|| "unknown".into(), |m| m.to_string())
        );
    }
    if let Some(o) = r.lamports_out {
        out += &format!("leaves the wallet: {}\n", sol(o));
    }
    if let Some(f) = r.network_fee {
        out += &format!("  of which network fee: {}\n", sol(f));
    }
    if let Some(s) = &r.simulation {
        out += &format!(
            "simulation: slot {}, {} CU, {}\n",
            s.slot,
            s.units_consumed.unwrap_or_default(),
            s.err
                .as_ref()
                .map_or_else(|| "ok".to_string(), |e| format!("failed: {e}"))
        );
    }
    if r.refusals.is_empty() {
        out += "signing offered: yes\n";
    } else {
        out += "signing offered: no\n";
        for x in &r.refusals {
            out += &format!("  refused: {x}\n");
        }
    }
    out
}
