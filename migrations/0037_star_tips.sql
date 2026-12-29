CREATE TABLE support_star_tips (
    id                          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    bot_id                      BIGINT  NOT NULL CHECK (bot_id > 0),
    user_id                     BIGINT  NOT NULL CHECK (user_id > 0),
    amount                      INTEGER NOT NULL CHECK (amount IN (50, 100, 250)),
    currency                    TEXT    NOT NULL DEFAULT 'XTR' CHECK (currency = 'XTR'),
    payload                     TEXT    NOT NULL UNIQUE,
    checkout_query_id           TEXT    UNIQUE,
    checkout_approved_at        TIMESTAMPTZ,
    telegram_payment_charge_id  TEXT,
    paid_at                     TIMESTAMPTZ,
    receipt_claimed_at          TIMESTAMPTZ,
    refund_reserved_at          TIMESTAMPTZ,
    refunded_at                 TIMESTAMPTZ,
    created_at                  TIMESTAMPTZ NOT NULL DEFAULT now(),
    expires_at                  TIMESTAMPTZ NOT NULL,
    CHECK ((telegram_payment_charge_id IS NOT NULL) = (paid_at IS NOT NULL)),
    CHECK (paid_at IS NULL OR checkout_query_id IS NOT NULL),
    CHECK (receipt_claimed_at IS NULL OR paid_at IS NOT NULL),
    CHECK (refund_reserved_at IS NULL OR paid_at IS NOT NULL),
    CHECK (refunded_at IS NULL OR telegram_payment_charge_id IS NOT NULL),
    CHECK ((checkout_approved_at IS NULL) = (checkout_query_id IS NULL))
);

CREATE UNIQUE INDEX support_star_tips_charge_unique
    ON support_star_tips (bot_id, telegram_payment_charge_id)
    WHERE telegram_payment_charge_id IS NOT NULL;

CREATE INDEX support_star_tips_user_paid
    ON support_star_tips (bot_id, user_id, paid_at DESC)
    WHERE telegram_payment_charge_id IS NOT NULL;

CREATE INDEX support_star_tips_expiry
    ON support_star_tips (expires_at)
    WHERE telegram_payment_charge_id IS NULL;
