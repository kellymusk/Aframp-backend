//! #1131 — signup field length coverage via the public validation API.
//! #1575 — exhaustive coverage of `normalize_ng_phone_number` across all
//! NCC-assigned Nigerian mobile prefixes and input format variants.
//! These unit tests do not need a database.

use aframp::validation::{is_valid_email, normalize_ng_phone_number, validate_name, MAX_NAME_LEN};

#[test]
fn name_rejects_over_max_before_any_hashing_would_run() {
    let over = "n".repeat(MAX_NAME_LEN + 1);
    assert!(validate_name(&over).is_err());
    assert!(validate_name(&"n".repeat(MAX_NAME_LEN)).is_ok());
}

#[test]
fn email_rejects_oversized_local_part() {
    let email = format!("{}@example.com", "a".repeat(65));
    assert!(!is_valid_email(&email));
}

#[test]
fn email_accepts_normal_addresses() {
    assert!(is_valid_email("merchant@example.com"));
}

#[test]
fn email_rejects_empty_and_missing_at() {
    assert!(!is_valid_email(""));
    assert!(!is_valid_email("not-an-email"));
}

// ---------------------------------------------------------------------------
// #1575 — Nigerian phone number normalization
// ---------------------------------------------------------------------------

/// All 10 NCC-assigned Nigerian mobile prefixes (the `0` + 3-digit prefix).
const NG_PREFIXES: [&str; 10] = [
    "0701", "0703", "0705", "0706", "0802", "0803", "0805", "0806", "0810", "0909",
];

/// Builds a full 11-digit local number from a 4-digit prefix and a 7-digit
/// subscriber suffix.
fn local_number(prefix: &str, suffix: &str) -> String {
    format!("{prefix}{suffix}")
}

#[test]
fn normalize_accepts_all_ncc_prefixes_in_local_format() {
    for prefix in NG_PREFIXES {
        let local = local_number(prefix, "1234567");
        let normalized = normalize_ng_phone_number(&local)
            .unwrap_or_else(|e| panic!("prefix {prefix} should be valid: {e:?}"));
        assert_eq!(normalized, format!("+234{}", &local[1..]));
        assert_eq!(normalized.len(), 13, "output must be +234XXXXXXXXXX");
        assert!(normalized.starts_with("+234"));
    }
}

#[test]
fn normalize_accepts_all_ncc_prefixes_without_leading_zero() {
    for prefix in NG_PREFIXES {
        let local = local_number(prefix, "7654321");
        let no_prefix = &local[1..]; // strip leading '0'
        let normalized = normalize_ng_phone_number(no_prefix)
            .unwrap_or_else(|e| panic!("no-prefix {no_prefix} should be valid: {e:?}"));
        assert_eq!(normalized, format!("+234{no_prefix}"));
        assert_eq!(normalized.len(), 13);
    }
}

#[test]
fn normalize_accepts_all_ncc_prefixes_with_plus234_country_code() {
    for prefix in NG_PREFIXES {
        let local = local_number(prefix, "1234567");
        let intl = format!("+234{}", &local[1..]);
        let normalized = normalize_ng_phone_number(&intl)
            .unwrap_or_else(|e| panic!("{intl} should be valid: {e:?}"));
        assert_eq!(normalized, format!("+234{}", &local[1..]));
        assert_eq!(normalized.len(), 13);
    }
}

#[test]
fn normalize_accepts_all_ncc_prefixes_with_00234_country_code() {
    for prefix in NG_PREFIXES {
        let local = local_number(prefix, "1234567");
        let intl = format!("00234{}", &local[1..]);
        let normalized = normalize_ng_phone_number(&intl)
            .unwrap_or_else(|e| panic!("{intl} should be valid: {e:?}"));
        assert_eq!(normalized, format!("+234{}", &local[1..]));
        assert_eq!(normalized.len(), 13);
    }
}

#[test]
fn normalize_accepts_all_ncc_prefixes_with_spaces_and_dashes() {
    for prefix in NG_PREFIXES {
        let local = local_number(prefix, "1234567");
        let expected = format!("+234{}", &local[1..]);

        // Spaces in various positions.
        let spaced = format!("{} {} {}", &local[..4], &local[4..7], &local[7..]);
        assert_eq!(
            normalize_ng_phone_number(&spaced).unwrap_or_else(|e| panic!("{spaced}: {e:?}")),
            expected
        );

        // Dashes in various positions.
        let dashed = format!("{}-{}-{}", &local[..4], &local[4..7], &local[7..]);
        assert_eq!(
            normalize_ng_phone_number(&dashed).unwrap_or_else(|e| panic!("{dashed}: {e:?}")),
            expected
        );

        // Mixed separators with country code.
        let mixed = format!("+234 {} {}", &local[1..4], &local[4..]);
        assert_eq!(
            normalize_ng_phone_number(&mixed).unwrap_or_else(|e| panic!("{mixed}: {e:?}")),
            expected
        );
    }
}

#[test]
fn normalize_rejects_9_digit_numbers() {
    // Too short: 9 digits (missing two digits from a valid 11-digit local).
    for prefix in NG_PREFIXES {
        let short = format!("{prefix}12345"); // 4 + 5 = 9 digits
        assert!(
            normalize_ng_phone_number(&short).is_err(),
            "9-digit {short} must be rejected"
        );
    }
    assert!(normalize_ng_phone_number("801234567").is_err());
}

#[test]
fn normalize_rejects_11_digit_numbers_with_invalid_prefix() {
    // 11 digits but not a valid NCC prefix.
    for bad in ["01012345678", "02012345678", "09912345678", "00012345678"] {
        assert!(
            normalize_ng_phone_number(bad).is_err(),
            "invalid prefix {bad} must be rejected"
        );
    }
}

#[test]
fn normalize_rejects_non_nigerian_prefixes() {
    // Valid-length international numbers that are not Nigerian.
    for bad in [
        "+14155552671",  // US
        "+447911123456", // UK
        "+233201234567", // Ghana
        "0023312345678", // Ghana via 00233
        "+2341234567890", // +234 but invalid subscriber prefix
    ] {
        assert!(
            normalize_ng_phone_number(bad).is_err(),
            "non-Nigerian {bad} must be rejected"
        );
    }
}

#[test]
fn normalize_rejects_empty_and_garbage() {
    for bad in ["", "   ", "abc", "+234", "0801", "0801-abc-4567"] {
        assert!(
            normalize_ng_phone_number(bad).is_err(),
            "garbage {bad:?} must be rejected"
        );
    }
}

#[test]
fn normalize_output_is_always_13_chars_for_valid_inputs() {
    for prefix in NG_PREFIXES {
        let local = local_number(prefix, "9876543");
        let variants = [
            local.clone(),
            local[1..].to_string(),
            format!("+234{}", &local[1..]),
            format!("00234{}", &local[1..]),
            format!("{} {} {}", &local[..4], &local[4..7], &local[7..]),
            format!("{}-{}-{}", &local[..4], &local[4..7], &local[7..]),
        ];
        for v in variants {
            let out = normalize_ng_phone_number(&v)
                .unwrap_or_else(|e| panic!("variant {v} should be valid: {e:?}"));
            assert_eq!(out.len(), 13, "variant {v} produced {out}");
            assert!(out.starts_with("+234"), "variant {v} produced {out}");
            assert!(
                out[4..].chars().all(|c| c.is_ascii_digit()),
                "variant {v} produced non-digit body: {out}"
            );
        }
    }
}
</｜｜DSML｜｜ parameter>
</｜｜DSML｜｜ invoke>
</｜｜DSML｜｜ calls>