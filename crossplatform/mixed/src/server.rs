//! Tiny local web server for the demo page (std only, 127.0.0.1).
//!
//! GET /                          the demo page (web/index.html, embedded)
//! GET /convert?q=...             conversion as JSON
//! GET /learn?q=..&s=..&e=..&t=.. learn span [s,e) of q -> t, returns new conversion
//! GET /reset                     forget everything learned in the demo
//!
//! Safety: the Host header must name localhost (blocks DNS rebinding), and
//! /learn and /reset need the `X-JPK: 1` header, which a page on another
//! site cannot send without a CORS preflight this server never answers.
//! Input longer than `MAX_INPUT_CHARS` is refused with 413.

use crate::engine::{Conversion, Engine, Kind, MAX_INPUT_CHARS};
use crate::user::UserDict;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::Instant;

const PAGE: &str = include_str!("../web/index.html");

pub fn serve(mut engine: Engine, port: u16, user_path: &Path) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    eprintln!("demo running at http://localhost:{port}  (learning saved to {})", user_path.display());
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if let Err(e) = handle(&mut engine, stream, user_path, port) {
            eprintln!("request error: {e}");
        }
    }
    Ok(())
}

/// The request line plus headers may not exceed this many bytes.
const MAX_HEAD_BYTES: u64 = 64 * 1024;

fn handle(engine: &mut Engine, mut stream: TcpStream, user_path: &Path, port: u16) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?.take(MAX_HEAD_BYTES));
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // Read headers (GET only, no body); keep the two we check.
    let (mut host, mut jpk_header) = (String::new(), false);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
            if k == "host" {
                host = v.to_ascii_lowercase();
            } else if k == "x-jpk" && v == "1" {
                jpk_header = true;
            }
        }
    }
    let mut parts = request_line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    if method != "GET" {
        return respond(&mut stream, 405, "text/plain", "method not allowed");
    }
    let host_ok = [format!("localhost:{port}"), format!("127.0.0.1:{port}")].contains(&host);
    if !host_ok {
        return respond(&mut stream, 403, "text/plain", "forbidden host");
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let param = |name: &str| -> String {
        query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| percent_decode(v))
            .unwrap_or_default()
    };
    if matches!(path, "/learn" | "/reset") && !jpk_header {
        return respond(&mut stream, 403, "text/plain", "missing X-JPK header");
    }
    if param("q").chars().count() > MAX_INPUT_CHARS {
        return respond(&mut stream, 413, "text/plain", "input too long");
    }
    match path {
        "/" | "/index.html" => respond(&mut stream, 200, "text/html; charset=utf-8", PAGE),
        "/convert" => {
            let q = param("q");
            let body = convert_json(engine, &q, None);
            respond(&mut stream, 200, "application/json; charset=utf-8", &body)
        }
        "/learn" => {
            let q = param("q");
            let (s, e) = (param("s").parse().unwrap_or(0), param("e").parse().unwrap_or(0));
            let t = param("t");
            let won = engine.learn(&q, s, e, &t);
            if let Err(err) = engine.user.save(user_path) {
                eprintln!("could not save {}: {err}", user_path.display());
            }
            let body = convert_json(engine, &q, Some(won));
            respond(&mut stream, 200, "application/json; charset=utf-8", &body)
        }
        "/reset" => {
            engine.user = UserDict::new();
            let _ = std::fs::remove_file(user_path);
            respond(&mut stream, 200, "application/json", "{\"ok\":true}")
        }
        _ => respond(&mut stream, 404, "text/plain", "not found"),
    }
}

fn respond(stream: &mut TcpStream, code: u16, ctype: &str, body: &str) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        _ => "Error",
    };
    write!(
        stream,
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

fn convert_json(engine: &Engine, q: &str, learned: Option<bool>) -> String {
    let t = Instant::now();
    let conv: Conversion = engine.convert(q, true);
    let us = t.elapsed().as_secs_f64() * 1e6;
    let mut o = String::with_capacity(1024);
    o.push_str(&format!(
        "{{\"text\":{},\"us\":{:.0},\"nodes\":{},\"threshold\":{},\"learned_entries\":{}",
        js(&conv.text),
        us,
        conv.lattice_nodes,
        engine.confidence_threshold,
        engine.user.len()
    ));
    if let Some(w) = learned {
        o.push_str(&format!(",\"learn_won\":{w}"));
    }
    o.push_str(",\"segments\":[");
    for (i, s) in conv.segments.iter().enumerate() {
        if i > 0 {
            o.push(',');
        }
        let kind = match s.kind {
            Kind::Ja => "ja",
            Kind::En => "en",
            Kind::Vi => "vi",
            Kind::Ko => "ko",
            Kind::Num => "num",
            Kind::Sym => "sym",
            Kind::Kana => "kana",
            Kind::Lit => "lit",
        };
        let margin = if s.margin == i32::MAX { "null".to_string() } else { s.margin.to_string() };
        let ru = s.runner_up.as_deref().map(js).unwrap_or_else(|| "null".into());
        let rus = s.runner_up_span.map(|(a, b)| format!("[{a},{b}]")).unwrap_or_else(|| "null".into());
        let cands: Vec<String> = s.candidates.iter().take(12).map(|c| js(c)).collect();
        let flip = s.flip.as_deref().map(js).unwrap_or_else(|| "null".into());
        o.push_str(&format!(
            "{{\"start\":{},\"end\":{},\"text\":{},\"key\":{},\"kind\":\"{kind}\",\"margin\":{margin},\"confident\":{},\"learned\":{},\"runner_up\":{ru},\"runner_up_span\":{rus},\"flip\":{flip},\"candidates\":[{}]}}",
            s.start,
            s.end,
            js(&s.text),
            js(&s.key),
            s.confident,
            s.learned,
            cands.join(",")
        ));
    }
    o.push_str("]}");
    o
}

fn js(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < b.len() => {
                let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok());
                match hex {
                    Some(v) => {
                        out.push(v);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
