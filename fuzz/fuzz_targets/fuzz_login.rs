#![no_main]

//! Fuzzes what `POST /login` does before and around the database: the request
//! body, the pre-DB validation, the rate-limit key derived from
//! `X-Forwarded-For`, and the account lockout state machine.

use std::net::IpAddr;

use aframp::client_ip::rightmost_forwarded;
use aframp::models::LoginRequest;
use aframp::services::login_rate_limit::ip_key;
use aframp::services::users::{
    lockout_check, record_failure, LOCKOUT_DURATION_MINS, MAX_FAILED_ATTEMPTS,
};
use aframp::validation::{is_valid_email, normalize_email, MAX_PASSWORD_LEN};
use libfuzzer_sys::fuzz_target;

/// Bytes of input that drive the lockout script; the rest is text.
const SCRIPT_BYTES: usize = 64;

fuzz_target!(|data: &[u8]| {
    let (script, rest) = data.split_at(data.len().min(SCRIPT_BYTES));
    lockout_script(script);

    let Ok(text) = std::str::from_utf8(rest) else {
        return;
    };
    let _ = serde_json::from_str::<serde_json::Value>(text);

    // The real request type, not a local copy that can drift from it.
    if let Ok(req) = serde_json::from_str::<LoginRequest>(text) {
        let _over_limit = req.password.len() > MAX_PASSWORD_LEN;
        if is_valid_email(&req.email) {
            let once = normalize_email(&req.email);
            assert_eq!(normalize_email(&once), once, "normalize_email is not idempotent");
        }
    }

    rate_limit_key(text);
});

/// Plays the bytes as a series of login attempts against the lockout rules in
/// `users::login`: bit 0 is "password was right", the other bits are minutes
/// since the previous attempt, so locks both hold and expire. The first four
/// bytes seed the stored failure counter and the next four the clock.
fn lockout_script(script: &[u8]) {
    let word = |at: usize| -> [u8; 4] {
        let mut out = [0u8; 4];
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = script.get(at + i).copied().unwrap_or(0);
        }
        out
    };
    let mut count = i32::from_le_bytes(word(0));
    let mut now = i64::from(u32::from_le_bytes(word(4)));
    let mut locked_until: Option<i64> = None;

    for &step in script.iter().skip(8) {
        now += i64::from(step >> 1) * 60;
        let password_ok = step & 1 == 1;

        match lockout_check(count, locked_until, now) {
            // Locked: rejected whatever the password was, and nothing changes.
            Err(until) => {
                assert!(now < until, "reported locked after the lock expired");
                assert_eq!(Some(until), locked_until);
            }
            Ok(start) => {
                match locked_until {
                    Some(until) if now >= until => {
                        assert_eq!(start, 0, "an expired lock must start a fresh window")
                    }
                    _ => assert_eq!(start, count, "an unlocked account keeps its counter"),
                }
                if password_ok {
                    count = 0;
                    locked_until = None;
                } else {
                    let (next, lock) = record_failure(start);
                    assert_eq!(next, start.saturating_add(1));
                    assert_eq!(lock, next >= MAX_FAILED_ATTEMPTS, "lock threshold");
                    count = next;
                    if lock {
                        locked_until = Some(now + LOCKOUT_DURATION_MINS * 60);
                    }
                }
            }
        }
    }
}

/// The IP rate limit is keyed on the rightmost `X-Forwarded-For` entry. Whatever
/// a client puts before it, the key must be the address the proxy appended.
fn rate_limit_key(forwarded: &str) {
    let Some(ip) = rightmost_forwarded(forwarded.lines()) else {
        return;
    };
    let key = ip_key(ip);
    assert_eq!(key.strip_prefix("ip:").and_then(|s| s.parse::<IpAddr>().ok()), Some(ip));

    let spoofed = format!("{}, {ip}", forwarded.replace('\n', ","));
    assert_eq!(
        rightmost_forwarded([spoofed.as_str()]),
        Some(ip),
        "a client-supplied prefix changed the rate-limit key"
    );
}
