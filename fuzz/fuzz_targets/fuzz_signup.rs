#![no_main]

//! Fuzzes the field validation `POST /signup` runs on a request body, using
//! the real `SignupRequest` and the real validators, including the password
//! complexity rules.

use aframp::models::SignupRequest;
use aframp::validation::{
    is_valid_email, normalize_email, normalize_ng_phone_number, validate_name, validate_password,
    MAX_NAME_LEN,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let _ = serde_json::from_str::<serde_json::Value>(text);

    // The raw bytes are also a candidate password, so the complexity rules are
    // reached even when the input is not valid JSON.
    check_password(text);

    if let Ok(req) = serde_json::from_str::<SignupRequest>(text) {
        check_password(&req.password);
        check_email(&req.email);
        check_name(&req.name);
        check_phone(&req.phone_number);
    }
});

/// `validate_password` accepts exactly the passwords meeting all four rules,
/// and reports one message per rule that fails.
fn check_password(password: &str) {
    let long_enough = password.len() >= 8;
    let has_upper = password.chars().any(|c| c.is_ascii_uppercase());
    let has_digit = password.chars().any(|c| c.is_ascii_digit());
    let has_special = password
        .chars()
        .any(|c| c.is_ascii_graphic() && !c.is_ascii_alphanumeric());

    match validate_password(password) {
        Ok(()) => assert!(
            long_enough && has_upper && has_digit && has_special,
            "accepted a password that breaks a complexity rule"
        ),
        Err(errors) => {
            let failing = [long_enough, has_upper, has_digit, has_special]
                .iter()
                .filter(|ok| !**ok)
                .count();
            assert_eq!(errors.len(), failing, "one message per failed rule");
        }
    }
}

/// Normalising is idempotent, so the uniqueness check sees one address per inbox.
fn check_email(email: &str) {
    let once = normalize_email(email);
    assert_eq!(normalize_email(&once), once);
    if is_valid_email(email) {
        assert!(email.contains('@'));
    }
}

fn check_name(name: &str) {
    if let Ok(trimmed) = validate_name(name) {
        assert_eq!(trimmed, trimmed.trim());
        assert!(!trimmed.is_empty() && trimmed.chars().count() <= MAX_NAME_LEN);
    }
}

/// A normalised number is E.164 and normalises to itself.
fn check_phone(phone: &str) {
    if let Ok(normalised) = normalize_ng_phone_number(phone) {
        assert!(normalised.starts_with("+234") && normalised.len() == 14);
        assert_eq!(normalize_ng_phone_number(&normalised), Ok(normalised.clone()));
    }
}
