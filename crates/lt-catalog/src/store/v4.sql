ALTER TABLE book ADD COLUMN spread_shift INTEGER CHECK (spread_shift IS NULL OR spread_shift IN (0, 1));
