# Change password revokes existing sessions

**Issue:** [#1585](https://github.com/kellymusk/Aframp-backend/issues/1585)
**Component:** `src/api/auth.rs`, `src/services/users.rs`

`POST /auth/change-password` (body: `current_password`, `new_password`):

1. Verifies the current password and stores the new hash, stamping
   `password_changed_at`.
2. Calls `jwt::revoke_all_for_user` so every outstanding token for the user
   is added to `revoked_tokens`, and revokes the token used for the request.
3. Issues a fresh token (cookie + JSON body) so the current client stays
   logged in.

Any other device, or an attacker holding a stolen token, gets `401` on its
next request. Legacy tokens without a `jti` claim can't be revoked this way
(see `jwt::revoke`) and stay valid until they expire.
