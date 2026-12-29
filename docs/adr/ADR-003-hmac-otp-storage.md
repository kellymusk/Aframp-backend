# ADR-003: HMAC-based OTP code storage (not bcrypt/Argon2)

**Status:** Accepted  
**Date:** 2024-11-01  
**Deciders:** Core team

---

## Context

When a 6-digit OTP is created it must be stored in some form so that the
`/verify-otp` endpoint can confirm the code the user submits. Three options
were considered:

**Option A — Store the plain code**  
Write the code directly to the `otp_challenges.code` column. Simple, but means
anyone with database read access (or who sees a backup) can read outstanding
codes and log in as any pending-signup or logged-out user.

**Option B — Hash with bcrypt or Argon2**  
Hash the code the same way passwords are hashed. Protects against DB
exposure, but these algorithms are *intentionally slow*. With only 1 000 000
possible values, a single offline dictionary attack (compute all one million
hashes, build a lookup table) takes seconds to set up and forever to exploit —
the cost parameter buys almost nothing against a full precomputation of the
search space.

**Option C — HMAC-SHA256 keyed with a server secret**  
Compute `HMAC-SHA256(key=OTP_HMAC_SECRET, input=challenge_id || code)` and
store the hex digest. The secret lives in the environment, not the database. An
attacker who can read the database but not the environment variable cannot
reverse the stored hash — they lack the key.

---

## Decision

**Option C (HMAC-SHA256) was chosen.**

The implementation is in `src/services/otp.rs` (`hash_code` /
`verify_code` functions). Key properties:

- The HMAC key is `OTP_HMAC_SECRET`, which must live outside the database (env
  var / secret manager).
- The `challenge_id` (a UUID) is folded into the MAC input alongside the code.
  This means the same 6-digit code produces a different stored hash for every
  challenge row — a trivial defense-in-depth measure given that lookups are
  already scoped `WHERE id = $challenge_id`.
- Verification is a constant-time MAC comparison (`mac.verify_slice`), not a
  string equality check.

The choice is explained inline in the source:

> *A 6-digit code has only 1,000,000 possible values, so a bare hash of it —
> even salted — is trivially reversible by anyone with DB read access
> (precompute all million hashes once, look up forever; the search space is the
> bottleneck, not precomputation). HMAC keyed with a secret that lives outside
> the database is what actually stops that.*

### Why HMAC-SHA256 and not Argon2

Argon2 (and bcrypt/scrypt) exist to make *guessing* expensive when the only
thing standing between an attacker and the secret is the hash itself. That
assumption does not hold here:

- The security of the stored digest rests on the **HMAC key**, not on the
  work factor. An attacker without `OTP_HMAC_SECRET` cannot mount an offline
  guess at all, regardless of how fast the hash is.
- A 6-digit code has a search space of only 1 000 000. Work-factor hardening
  cannot meaningfully protect a space that small — an attacker who *does* hold
  the key can enumerate it in seconds whether the hash is Argon2 or HMAC.
- Verification happens on every `/verify-otp` request and must stay fast
  (microseconds). A memory-hard KDF would add latency and CPU/memory pressure
  for no security gain given the above.

In short: **the HMAC key is the secret; the hash function only needs to be a
fast, keyed, constant-time primitive.** Argon2 would be the right choice for
long-lived credentials (passwords, API keys), where there is no external key
and the work factor is the only defense.

---

## Threat model

This design assumes a specific split of capabilities. The table below states
what each adversary can and cannot do.

| Adversary | Has DB read access | Has `OTP_HMAC_SECRET` | Can recover/forge OTP codes? |
|-----------|:------------------:|:---------------------:|------------------------------|
| DB dump / backup leak | Yes | No | **No.** Stored digests are useless without the key; the 1 000 000-value space cannot be searched without recomputing the MAC. |
| Read-only DB replica access | Yes | No | **No.** Same as above. |
| Secret-manager / env compromise | No | Yes | **Yes, in principle** — but only for challenges whose `challenge_id` is also known. Rotate the key immediately (see below). |
| Full compromise (DB + key) | Yes | Yes | **Yes.** Precompute the space in seconds. This is the worst case and is treated as a full breach. |
| Network attacker (no DB, no key) | No | No | **No.** Must still guess the code online, bounded by rate limiting and expiry. |

Key points:

- **DB read access alone is not sufficient** to exploit stored codes. This is
  the primary threat the design defends against (backups, replicas, SQL
  injection that only reads).
- **The HMAC key is the crown jewel.** It must never be stored in the database,
  committed to the repo, or logged. It must be distinct from `JWT_SECRET` and
  `WALLET_ENCRYPTION_KEY`.
- **Online guessing** is handled separately by rate limiting and challenge
  expiry, not by the hash function.
- If both the database and the key are exposed, treat it as a full compromise:
  rotate the key and invalidate all outstanding challenges.

---

## Key Rotation

`OTP_HMAC_SECRET` is a single global key. Because every stored digest is
computed with it, **rotating the key invalidates every in-flight challenge**:
any code issued before the rotation will fail `verify_code` after it, since the
recomputed MAC will no longer match the stored digest.

This is the correct safe-fail behaviour — a rotation is performed precisely
when the old key may be compromised, so outstanding codes must not be trusted.
The impact is bounded: OTP challenges are short-lived and single-use, so
affected users simply request a new code.

### Safe rotation procedure

1. **Announce / schedule** the rotation in a low-traffic window. Expect a brief
   spike in "code expired / invalid" errors and re-request traffic.
2. **Generate a new secret** with sufficient entropy (e.g. 32 random bytes,
   base64-encoded). Do not reuse the old value or any other service secret.
3. **Update the secret** in the secret manager / environment for all instances
   of the service. Deploy or restart so every instance picks up the new value.
   During a rolling deploy, instances with the old and new key will disagree —
   prefer a coordinated restart, or accept that challenges issued before the
   switch will fail.
4. **Invalidate outstanding challenges** (optional but recommended): delete or
   expire rows in `otp_challenges` so users are prompted to request a fresh
   code rather than hitting a confusing verification failure.
5. **Verify** that new challenges issued after the rotation verify correctly,
   and that old codes are rejected.
6. **Destroy the old key** from the secret manager once all instances are on
   the new value. Record the rotation in the ops log.

> **Note:** There is no dual-key / grace-period support in the current
> implementation. A rotation is a hard cutover. If zero-downtime rotation is
> ever required, the schema and `hash_code`/`verify_code` would need to support
> a key version or a list of accepted keys — out of scope for this ADR.

See the ops runbooks for the operational checklist that accompanies this
procedure.

---

## Why 6 decimal digits, and the online brute-force risk

Six decimal digits were chosen as a deliberate UX/security trade-off:

- **Keyspace:** `generate_code()` produces a uniformly random value in
  `0..=999_999`, i.e. **1,000,000 possible codes**.
- **Usability:** 6 digits is the de-facto standard for SMS/email OTPs — short
  enough to type on any device, long enough that a single blind guess is
  hopeless. Longer codes (8+) measurably increase mistyped-entry and
  abandonment rates for no meaningful gain once online guessing is throttled.
- **Online guessing is the only realistic attack** (offline attacks are already
  defeated by the HMAC storage above). The relevant controls are:

| Control | Value | Effect on online guessing |
| --- | --- | --- |
| `MAX_ATTEMPTS` | 5 per challenge | Caps guesses per challenge at 5 |
| `CODE_TTL_SECS` | 600 s (10 min) | Bounds the window a challenge is live |
| Per-IP login rate limiting | existing middleware | Bounds challenges an attacker can create/attack per IP |

**Per-challenge brute-force probability.** With 5 attempts against a
1,000,000-value space, the chance a single challenge is guessed is at most
`5 / 1,000,000 = 0.0005%` (5e-6). This is the figure documented by the test
`brute_force_probability_is_bounded` in `src/services/otp.rs`.

**Acceptable risk threshold.** We accept a per-challenge success probability of
**≤ 0.001% (1e-5)**. The current design sits at 5e-6, comfortably under that
bound. If `MAX_ATTEMPTS` were raised, or the keyspace reduced, the threshold
would be breached and this ADR must be revisited.

**Residual risk at scale.** An attacker who knows many `challenge_id`s (they are
public UUIDs returned by signup/login) could spread 5 guesses across many
challenges. This is why the per-IP login rate limiting matters: it bounds how
many challenges can be minted and attacked from one source. If abuse is
observed, the follow-up mitigations are (a) a shorter resend cooldown, and
(b) per-challenge attempt rate limiting with exponential backoff — both noted
as open items below.

---

## Security Model

Everything in this section is read from the constants in `src/services/otp.rs`
and `src/services/login_rate_limit.rs`. It is the one place to check before
changing any of them.

### Parameters

| Parameter | Value | Defined in | What it bounds |
| --- | --- | --- | --- |
| Code length | 6 decimal digits (`CODE_DIGITS`) | `otp.rs` | Size of the space a guess is drawn from |
| Keyspace | 1,000,000 (`CODE_KEYSpace`) | `otp.rs` | Odds of one guess: 1 in 1,000,000 |
| Lockout | 5 wrong guesses per challenge (`MAX_ATTEMPTS`) | `otp.rs` | Guesses per code. After the 5th, `verify` returns `Locked` |
| TTL | 600 s (`CODE_TTL_SECS`) | `otp.rs` | How long a code can be used |
| Resend cooldown | 60 s (`RESEND_COOLDOWN_SECS`) | `otp.rs` | How often a code is rotated; a rotation resets the attempt counter to 0 |
| New-challenge cap | 5 per phone and purpose per hour (`MAX_SENDS_PER_HOUR`) | `otp.rs` | Brand-new challenge rows only. Rotating an existing live challenge does not count |
| IP rate limit | 20 attempts per client IP per 900 s (`IP_LIMIT`, `WINDOW_SECS`) | `login_rate_limit.rs` | `POST /login` only |

`POST /verify-otp` has **no per-IP limit**. The only thing limiting guesses
against a challenge is `MAX_ATTEMPTS`. The IP rate limit sits in front of
`/login`, where it limits how many login challenges one address can trigger.

### Brute-force probability per challenge

An attacker who knows a `challenge_id` (they are public UUIDs) gets
`MAX_ATTEMPTS` guesses at one uniformly random code:

```
p = MAX_ATTEMPTS / 10^CODE_DIGITS = 5 / 1,000,000 = 5e-6 = 0.0005%
```

The accepted ceiling is **0.001%**, held in `ACCEPTABLE_PER_CHALLENGE_SUCCESS_PCT`
in `otp.rs`, so the current design has 2x headroom. That constant is
documentation only: nothing in the code or the test suite asserts it. (The
`brute_force_probability_is_bounded` test named elsewhere in the ADRs does not
exist in the repository.) Treat this table as the check until a test does.

### How relaxing each parameter changes it

Each row changes one parameter and keeps the others at their current value.

| Change | New `p` per challenge | Against the 0.001% ceiling |
| --- | --- | --- |
| Current: 6 digits, 5 attempts | 0.0005% | Within, 2x headroom |
| `MAX_ATTEMPTS` 5 to 10 | 0.001% | At the ceiling, no headroom |
| `MAX_ATTEMPTS` 5 to 20 | 0.002% | Breached |
| `MAX_ATTEMPTS` 5 to 3 | 0.0003% | Within |
| 6 to 5 digits | 0.005% | Breached, 5x over |
| 6 to 4 digits | 0.05% | Breached, 50x over |
| 6 to 8 digits | 0.000005% | Within, 200x headroom |
| `CODE_TTL_SECS` 600 to 3600 | 0.0005% (unchanged) | Within |
| Remove the IP rate limit | 0.0005% (unchanged) | Within, but see the aggregate table |

`CODE_TTL_SECS` does not change `p`, because the attempt cap runs out long
before the clock does. A longer TTL widens the window in which an intercepted
or shoulder-surfed code is still good, and the window in which the 5 guesses
can be spread out. The IP rate limit also leaves `p` alone and acts on the
number of challenges an attacker can attack.

### Aggregate exposure

`p` is per code. What an attacker can reach in an hour is `n` codes at about
`n x p`, so the controls that cap `n` are the ones that matter:

| Scenario (one phone and purpose, one hour) | `n` | Success probability |
| --- | --- | --- |
| One challenge, never rotated | 1 | 0.0005% |
| Rotated at every cooldown (`3600 / RESEND_COOLDOWN_SECS`) | 60 | about 0.03% |
| Cooldown relaxed 60 s to 30 s | 120 | about 0.06% |
| `/login` from one IP at `IP_LIMIT` (`4 x 20` attempts per hour) | up to 80 | about 0.04% |

The rotation row follows from `upsert_challenge`: after the cooldown an existing
challenge gets a new code and `attempts = 0`, and `MAX_SENDS_PER_HOUR` is only
checked when a new row would be created. So the 0.001% ceiling holds per code,
not per phone per hour. If the ceiling is meant to hold per hour, the resend
cooldown or the attempt reset is the parameter to change, not the digit count.

### Rules for changing a parameter

1. Recompute `p = MAX_ATTEMPTS / 10^CODE_DIGITS` and compare it with
   `ACCEPTABLE_PER_CHALLENGE_SUCCESS_PCT`. If it is breached, either lower the
   attempts, add digits, or raise the ceiling in this ADR with a reason.
2. Changing `RESEND_COOLDOWN_SECS`, `MAX_SENDS_PER_HOUR` or `IP_LIMIT` changes
   the aggregate table, not `p`. Update the table.
3. Offline attacks are out of scope here; they are covered by the HMAC storage
   above and the threat model table.

---

## Consequences

**Positive:**

- A database dump without `OTP_HMAC_SECRET` reveals no exploitable code
  information — the stored digest is useless to an attacker who doesn't hold
  the key.
- HMAC-SHA256 is constant-time by construction (via the `hmac` crate's
  `verify_slice`), avoiding timing side-channels.
- Verification is fast (microseconds) — no UX impact from hash stretching.
- Online brute-force risk is bounded and documented (≤ 0.001% per challenge).

**Negative / open items:**

- Security depends entirely on `OTP_HMAC_SECRET` remaining secret. If it leaks
  alongside the database, an attacker can precompute the full space in seconds.
  The secret must be rotated promptly if compromise is suspected; outstanding
  challenges will be invalidated (they will fail verification), which is the
  correct safe-fail behaviour. See **Key Rotation** above.
- `OTP_HMAC_SECRET` must be distinct from `JWT_SECRET` and
  `WALLET_ENCRYPTION_KEY`. Reusing any secret across multiple purposes
  undermines isolation.
- **Open item:** consider reducing the resend cooldown further and/or adding
  per-challenge attempt rate limiting with exponential backoff to harden the
  multi-challenge attack surface described above.
- This choice is appropriate for short-lived, single-use codes. **Do not apply
  this pattern to long-lived credentials** (passwords, API keys) — those
  require a memory-hard KDF (Argon2, bcrypt, scrypt).
