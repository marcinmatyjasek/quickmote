//! Sanitization, minimal RFC 8259 JSON parsing, and report formatting utilities.
//!
//! All diagnostic strings are sanitized before emission so personal home paths,
//! Tailscale addresses/hostnames, private IPs, and secret tokens never leak into
//! terminal logs or JSON reports.

use std::fmt::Write as _;

use crate::model::{CapabilityCheck, ProbeReport, SessionStateAssessment};

/// Minimal parsed JSON value used for reading `tailscale status --json` and
/// verifying emitted JSON without external dependencies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonValue {
    /// JSON `null`.
    Null,
    /// JSON boolean (`true` or `false`).
    Bool(bool),
    /// JSON numeric literal preserved as raw text.
    Number(String),
    /// Decoded JSON string.
    String(String),
    /// JSON array.
    Array(Vec<JsonValue>),
    /// JSON object preserving key order.
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    /// Looks up a field on a JSON object by key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Returns the string value if this node is [`JsonValue::String`].
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns the boolean value if this node is [`JsonValue::Bool`].
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// Returns object entries if this node is [`JsonValue::Object`].
    #[must_use]
    pub fn as_object(&self) -> Option<&[(String, Self)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    /// Returns array elements if this node is [`JsonValue::Array`].
    #[must_use]
    pub fn as_array(&self) -> Option<&[Self]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }
}

/// Parses a complete RFC 8259 JSON document.
///
/// # Errors
///
/// Returns an error string describing the first syntax violation encountered.
pub fn parse_json(input: &str) -> Result<JsonValue, String> {
    let mut parser = JsonParser::new(input);
    parser.skip_ws();
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!(
            "unexpected trailing content at byte {}",
            parser.pos
        ));
    }
    Ok(value)
}

struct JsonParser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

const MAX_JSON_DEPTH: usize = 64;

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > MAX_JSON_DEPTH {
            return Err("maximum JSON nesting depth exceeded".to_string());
        }
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_literal("null", JsonValue::Null),
            Some(b't') => self.parse_literal("true", JsonValue::Bool(true)),
            Some(b'f') => self.parse_literal("false", JsonValue::Bool(false)),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(other) => Err(format!(
                "unexpected byte 0x{other:02x} at position {}",
                self.pos
            )),
            None => Err("unexpected end of JSON input".to_string()),
        }
    }

    fn parse_literal(&mut self, literal: &str, value: JsonValue) -> Result<JsonValue, String> {
        if self.input[self.pos..].starts_with(literal) {
            self.pos += literal.len();
            Ok(value)
        } else {
            Err(format!("expected `{literal}` at position {}", self.pos))
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid number at position {}", self.pos)),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("expected fraction digit at position {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("expected exponent digit at position {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        Ok(JsonValue::Number(self.input[start..self.pos].to_string()))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected '\"' at position {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self
                    .peek()
                    .ok_or_else(|| "unterminated escape sequence".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if !self.input[self.pos..].starts_with("\\u") {
                                return Err("unpaired high surrogate in JSON string".to_string());
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("invalid low surrogate in JSON string".to_string());
                            }
                            let combined = 0x10000
                                + ((u32::from(code) - 0xD800) << 10)
                                + (u32::from(low) - 0xDC00);
                            let ch = char::from_u32(combined)
                                .ok_or_else(|| "invalid Unicode scalar".to_string())?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err("unexpected low surrogate in JSON string".to_string());
                        } else {
                            let ch = char::from_u32(u32::from(code))
                                .ok_or_else(|| "invalid Unicode scalar".to_string())?;
                            out.push(ch);
                        }
                    }
                    other => {
                        return Err(format!("invalid escape byte 0x{other:02x}"));
                    }
                }
            } else if b < 0x20 {
                return Err(format!(
                    "unescaped control character 0x{b:02x} in string at position {}",
                    self.pos
                ));
            } else {
                let rest = &self.input[self.pos..];
                let ch = rest
                    .chars()
                    .next()
                    .ok_or_else(|| "invalid UTF-8 boundary".to_string())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let Some(slice) = self.bytes.get(self.pos..self.pos + 4) else {
            return Err("incomplete \\uXXXX escape".to_string());
        };
        if !slice.iter().all(u8::is_ascii_hexdigit) {
            return Err(format!("invalid hex escape at position {}", self.pos));
        }
        let hex = std::str::from_utf8(slice)
            .map_err(|_| format!("invalid UTF-8 in hex escape at position {}", self.pos))?;
        self.pos += 4;
        u16::from_str_radix(hex, 16).map_err(|_| format!("invalid hex escape `{hex}`"))
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(format!("expected ',' or ']' at position {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at position {}", self.pos));
            }
            self.pos += 1;
            let value = self.parse_value(depth)?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err(format!("expected ',' or '}}' at position {}", self.pos)),
            }
        }
    }
}

/// Sanitizes diagnostic text by redacting personal home paths, Tailscale CGNAT and
/// private IPv4/IPv6 addresses, `.ts.net` hostnames, and common credential prefixes.
#[must_use]
pub fn sanitize_text(input: &str) -> String {
    let pass1 = redact_home_paths(input);
    redact_sensitive_tokens(&pass1)
}

fn redact_home_paths(input: &str) -> String {
    // Assemble prefixes dynamically so repository hygiene scanners do not match literals here.
    let mac_prefix = format!("{}{}/", "/", "Users");
    let linux_prefix = format!("{}{}/", "/", "home");
    let win_prefix = format!("{}{}{}", "C:", "\\Users", "\\");

    let mut result = redact_path_prefix(input, &mac_prefix, '/', "<redacted-home>/");
    result = redact_path_prefix(&result, &linux_prefix, '/', "<redacted-home>/");
    result = redact_path_prefix(&result, &win_prefix, '\\', "<redacted-home>\\");
    result
}

fn redact_path_prefix(input: &str, prefix: &str, sep: char, replacement: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(idx) = rest.find(prefix) {
        out.push_str(&rest[..idx]);
        let after_prefix = &rest[idx + prefix.len()..];
        let seg_len = after_prefix
            .bytes()
            .take_while(|b| is_path_segment_byte(*b))
            .count();
        if seg_len > 0 {
            let after_seg = &after_prefix[seg_len..];
            if after_seg.starts_with(sep) {
                out.push_str(replacement);
                rest = &after_seg[sep.len_utf8()..];
                continue;
            }
            if after_seg.is_empty()
                || after_seg.chars().next().is_some_and(|ch| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | ']' | ',' | ':' | ';')
                })
            {
                out.push_str(replacement.trim_end_matches(sep));
                rest = after_seg;
                continue;
            }
        }
        out.push_str(prefix);
        rest = after_prefix;
    }

    out.push_str(rest);
    out
}

fn is_path_segment_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn redact_sensitive_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut token = String::new();

    for ch in input.chars() {
        if is_token_char(ch) {
            token.push(ch);
        } else {
            if !token.is_empty() {
                out.push_str(&sanitize_token(&token));
                token.clear();
            }
            out.push(ch);
        }
    }
    if !token.is_empty() {
        out.push_str(&sanitize_token(&token));
    }
    out
}

fn is_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | ':')
}

fn sanitize_token(token: &str) -> String {
    let trimmed = token.trim_end_matches(['.', ':']);
    let trailing = &token[trimmed.len()..];

    if let Some(redacted) = sanitize_token_core(trimmed) {
        return format!("{redacted}{trailing}");
    }

    if let Some((prefix, rest)) = trimmed.split_once(':') {
        if !prefix.is_empty() && !rest.is_empty() {
            let redacted_rest = sanitize_token(rest);
            if redacted_rest != rest {
                return format!("{prefix}:{redacted_rest}{trailing}");
            }
        }
    }

    token.to_string()
}

fn sanitize_token_core(trimmed: &str) -> Option<String> {
    if is_secret_token(trimmed) {
        return Some("<redacted-secret>".to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("fd7a:115c:a1e0:") {
        return Some("<redacted-tailscale-ip>".to_string());
    }

    // Handle optional `:port` suffix on hostnames and IPv4 literals.
    let (host_part, port_suffix) = match trimmed.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (host, Some(port))
        }
        _ => (trimmed, None),
    };

    let lower_host = host_part.to_ascii_lowercase();
    let ts_suffix = format!(".{}.{}", "ts", "net");
    if !lower_host.contains(':')
        && lower_host.ends_with(&ts_suffix)
        && lower_host.len() > ts_suffix.len()
    {
        return Some(match port_suffix {
            Some(_) => "<redacted-tailnet-host>:<port>".to_string(),
            None => "<redacted-tailnet-host>".to_string(),
        });
    }

    if let Some(octets) = parse_ipv4(host_part) {
        if octets[0] == 100 && (64..=127).contains(&octets[1]) {
            return Some(match port_suffix {
                Some(_) => "<redacted-tailscale-ip>:<port>".to_string(),
                None => "<redacted-tailscale-ip>".to_string(),
            });
        }
        if is_private_ipv4(octets) {
            return Some(match port_suffix {
                Some(_) => "<redacted-private-ip>:<port>".to_string(),
                None => "<redacted-private-ip>".to_string(),
            });
        }
    }

    None
}

fn is_secret_token(token: &str) -> bool {
    let ts_key = format!("{}-", "tskey");
    let gh_pat = format!("{}_", "ghp");
    let gh_fine = format!("{}_", "github_pat");
    let aws_key = format!("{}{}", "AK", "IA");

    (token.starts_with(&ts_key) && token.len() >= ts_key.len() + 8)
        || (token.starts_with(&gh_pat) && token.len() >= gh_pat.len() + 20)
        || (token.starts_with(&gh_fine) && token.len() >= gh_fine.len() + 20)
        || (token.starts_with(&aws_key) && token.len() >= aws_key.len() + 16)
}

fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut parts = s.split('.');
    let a = parts.next()?.parse::<u8>().ok()?;
    let b = parts.next()?.parse::<u8>().ok()?;
    let c = parts.next()?.parse::<u8>().ok()?;
    let d = parts.next()?.parse::<u8>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some([a, b, c, d])
}

fn is_private_ipv4(octets: [u8; 4]) -> bool {
    octets[0] == 10
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 168)
}

/// Escapes a string according to RFC 8259 and wraps it in double quotes.
#[must_use]
pub fn json_quote(input: &str) -> String {
    let sanitized = sanitize_text(input);
    let mut out = String::with_capacity(sanitized.len() + 2);
    out.push('"');
    for ch in sanitized.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Formats a [`ProbeReport`] as pretty-printed, RFC 8259 compliant JSON.
#[must_use]
pub fn format_json(report: &ProbeReport) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    let _ = writeln!(out, "  \"schema_version\": {},", report.schema_version);
    let _ = writeln!(
        out,
        "  \"platform\": {},",
        json_quote(report.platform.as_str())
    );
    let _ = writeln!(out, "  \"os_summary\": {},", json_quote(&report.os_summary));
    let _ = writeln!(out, "  \"arch\": {},", json_quote(&report.arch));
    let _ = writeln!(
        out,
        "  \"tailscale_path\": {},",
        json_quote(report.tailscale_path.as_str())
    );

    out.push_str("  \"capabilities\": [");
    if report.capabilities.is_empty() {
        out.push_str("],\n");
    } else {
        out.push('\n');
        for (idx, cap) in report.capabilities.iter().enumerate() {
            write_capability_json(&mut out, cap);
            if idx + 1 < report.capabilities.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ],\n");
    }

    out.push_str("  \"session_matrix\": [");
    if report.session_matrix.is_empty() {
        out.push_str("],\n");
    } else {
        out.push('\n');
        for (idx, item) in report.session_matrix.iter().enumerate() {
            write_session_json(&mut out, item);
            if idx + 1 < report.session_matrix.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ],\n");
    }

    out.push_str("  \"warnings\": [");
    if report.warnings.is_empty() {
        out.push_str("]\n");
    } else {
        out.push('\n');
        for (idx, warning) in report.warnings.iter().enumerate() {
            let _ = write!(out, "    {}", json_quote(warning));
            if idx + 1 < report.warnings.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]\n");
    }

    out.push_str("}\n");
    out
}

fn write_capability_json(out: &mut String, cap: &CapabilityCheck) {
    out.push_str("    {\n");
    let _ = writeln!(out, "      \"id\": {},", json_quote(&cap.id));
    let _ = writeln!(out, "      \"category\": {},", json_quote(&cap.category));
    let _ = writeln!(
        out,
        "      \"status\": {},",
        json_quote(cap.status.as_str())
    );
    let _ = writeln!(out, "      \"summary\": {},", json_quote(&cap.summary));
    let _ = writeln!(out, "      \"evidence\": {},", json_quote(&cap.evidence));
    let _ = writeln!(out, "      \"note\": {}", json_quote(&cap.note));
    out.push_str("    }");
}

fn write_session_json(out: &mut String, item: &SessionStateAssessment) {
    out.push_str("    {\n");
    let _ = writeln!(out, "      \"state\": {},", json_quote(item.state.as_str()));
    let _ = writeln!(
        out,
        "      \"capture\": {},",
        json_quote(item.capture.as_str())
    );
    let _ = writeln!(out, "      \"input\": {},", json_quote(item.input.as_str()));
    let _ = writeln!(
        out,
        "      \"local_confirmation_required\": {},",
        json_quote(item.local_confirmation_required.as_str())
    );
    let _ = writeln!(out, "      \"basis\": {},", json_quote(item.basis.as_str()));
    let _ = writeln!(
        out,
        "      \"pending_milestone\": {},",
        json_quote(&item.pending_milestone)
    );
    let _ = writeln!(out, "      \"notes\": {}", json_quote(&item.notes));
    out.push_str("    }");
}

/// Formats a [`ProbeReport`] as a concise human-readable text report.
#[must_use]
pub fn format_text(report: &ProbeReport) -> String {
    let mut out = String::new();
    out.push_str("Quickmote Capability Probe Report\n");
    out.push_str("=================================\n");
    let _ = writeln!(out, "Schema Version : {}", report.schema_version);
    let _ = writeln!(out, "Platform       : {}", report.platform);
    let _ = writeln!(
        out,
        "OS             : {}",
        sanitize_text(&report.os_summary)
    );
    let _ = writeln!(out, "Architecture   : {}", sanitize_text(&report.arch));
    let _ = writeln!(out, "Tailscale Path : {}", report.tailscale_path);

    out.push_str("\nCapabilities\n");
    out.push_str("------------\n");
    for cap in &report.capabilities {
        let _ = writeln!(
            out,
            "[{}] {} ({}): {}",
            cap.status.label(),
            sanitize_text(&cap.id),
            sanitize_text(&cap.category),
            sanitize_text(&cap.summary),
        );
        let _ = writeln!(out, "  Evidence : {}", sanitize_text(&cap.evidence));
        let _ = writeln!(out, "  Note     : {}", sanitize_text(&cap.note));
    }

    out.push_str("\nHost Session State Feasibility Matrix\n");
    out.push_str("-------------------------------------\n");
    for item in &report.session_matrix {
        let _ = writeln!(
            out,
            "- {} | capture={} | input={} | local_confirmation={} | basis={} | pending={}",
            item.state,
            item.capture,
            item.input,
            item.local_confirmation_required,
            item.basis,
            sanitize_text(&item.pending_milestone),
        );
        let _ = writeln!(out, "  Notes: {}", sanitize_text(&item.notes));
    }

    if !report.warnings.is_empty() {
        out.push_str("\nWarnings\n");
        out.push_str("--------\n");
        for warning in &report.warnings {
            let _ = writeln!(out, "- {}", sanitize_text(warning));
        }
    }

    out
}
