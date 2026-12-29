ALTER TABLE support_star_tips
    DROP CONSTRAINT support_star_tips_amount_check,
    ADD CONSTRAINT support_star_tips_amount_check CHECK (amount IN (10, 25, 50, 100, 250));
