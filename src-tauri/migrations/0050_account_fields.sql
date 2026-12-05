-- Fields the account/profile screens read and write that 0001 did not cover.
ALTER TABLE store ADD COLUMN address TEXT;
ALTER TABLE users ADD COLUMN currency_preference TEXT;
