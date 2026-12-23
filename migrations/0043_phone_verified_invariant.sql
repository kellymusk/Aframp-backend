-- A phone can only be marked verified when there is a phone number to verify.
-- Signup's OTP transaction is the only path that sets phone_verified = true.
ALTER TABLE users
    ADD CONSTRAINT users_phone_verified_requires_number
    CHECK (NOT phone_verified OR phone_number IS NOT NULL);
