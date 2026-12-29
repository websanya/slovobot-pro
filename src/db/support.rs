use sqlx::PgPool;

use crate::error::AppResult;

pub async fn create_invoice(
    pool: &PgPool,
    bot_id: i64,
    user_id: i64,
    amount: i32,
) -> AppResult<String> {
    // Approved invoices can still receive a delayed successful_payment.
    sqlx::query(
        "DELETE FROM support_star_tips
        WHERE bot_id = $1 AND checkout_query_id IS NULL AND expires_at <= now()",
    )
    .bind(bot_id)
    .execute(pool)
    .await?;
    let payload = format!("tip:v1:{:032x}", rand::random::<u128>());
    sqlx::query(
        "INSERT INTO support_star_tips (bot_id, user_id, amount, payload, expires_at)
        VALUES ($1, $2, $3, $4, now() + interval '30 minutes')",
    )
    .bind(bot_id)
    .bind(user_id)
    .bind(amount)
    .bind(&payload)
    .execute(pool)
    .await?;
    Ok(payload)
}

pub async fn bind_checkout(
    pool: &PgPool,
    bot_id: i64,
    user_id: i64,
    amount: i32,
    payload: &str,
    query_id: &str,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL synchronous_commit = on")
        .execute(&mut *tx)
        .await?;
    let result = sqlx::query(
        "UPDATE support_star_tips
        SET checkout_query_id = $5, checkout_approved_at = COALESCE(checkout_approved_at, now())
        WHERE bot_id = $1 AND user_id = $2 AND amount = $3 AND payload = $4
          AND (checkout_query_id IS NULL OR checkout_query_id = $5)
          AND paid_at IS NULL AND expires_at > now()",
    )
    .bind(bot_id)
    .bind(user_id)
    .bind(amount)
    .bind(payload)
    .bind(query_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(result.rows_affected() == 1)
}

pub enum PaymentEvent {
    Message(chrono::DateTime<chrono::Utc>),
    History(chrono::DateTime<chrono::Utc>),
}

// Only a live update can claim the receipt. History may have recorded the
// very same payment first, but must never trigger a second acknowledgement.
pub async fn mark_paid(
    pool: &PgPool,
    bot_id: i64,
    user_id: i64,
    amount: i32,
    payload: &str,
    charge_id: &str,
    event: PaymentEvent,
) -> AppResult<Option<i64>> {
    let (paid_at, live) = match event {
        PaymentEvent::Message(date) => (date, true),
        PaymentEvent::History(date) => (date, false),
    };
    let id = sqlx::query_scalar(
        "UPDATE support_star_tips
        SET telegram_payment_charge_id = $5, paid_at = COALESCE(paid_at, $6),
            owner_alert_after = CASE WHEN paid_at IS NULL THEN now() ELSE owner_alert_after END,
            receipt_claimed_at = CASE WHEN $7 THEN now() END
        WHERE bot_id = $1 AND user_id = $2 AND amount = $3 AND payload = $4
          AND checkout_query_id IS NOT NULL AND refunded_at IS NULL AND refund_reserved_at IS NULL
          AND (paid_at IS NULL OR ($7 AND telegram_payment_charge_id = $5 AND receipt_claimed_at IS NULL))
        RETURNING id",
    )
    .bind(bot_id)
    .bind(user_id)
    .bind(amount)
    .bind(payload)
    .bind(charge_id)
    .bind(paid_at)
    .bind(live)
    .fetch_optional(pool)
    .await?;
    if live && id.is_none() {
        let known: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM support_star_tips
            WHERE bot_id = $1 AND user_id = $2 AND payload = $3 AND telegram_payment_charge_id = $4 AND amount = $5)")
            .bind(bot_id).bind(user_id).bind(payload).bind(charge_id).bind(amount).fetch_one(pool).await?;
        if !known {
            tracing::warn!("unmatched Stars payment, check transaction history");
        }
    }
    Ok(id)
}

/// Lease one due alert for this bot. A failed delivery becomes eligible again.
pub async fn claim_tip_alert(
    pool: &PgPool,
    bot_id: i64,
) -> AppResult<Option<(i64, i32, chrono::DateTime<chrono::Utc>, bool)>> {
    let tip = sqlx::query_as(
        "UPDATE support_star_tips
         SET owner_alert_after = now() + interval '90 seconds'
         WHERE id = (
             SELECT id FROM support_star_tips
             WHERE bot_id = $1
               AND owner_alert_after IS NOT NULL
               AND owner_alert_after <= now()
               AND paid_at IS NOT NULL
             ORDER BY owner_alert_after, id
             LIMIT 1 FOR UPDATE SKIP LOCKED
         )
         RETURNING id, amount, owner_alert_after, refunded_at IS NOT NULL",
    )
    .bind(bot_id)
    .fetch_optional(pool)
    .await?;
    Ok(tip)
}

/// Acknowledges a tip alert. Guarded by the lease value returned from
/// `claim_tip_alert`: a stale ack (lease already replaced after expiry)
/// is a no-op and reports false.
pub async fn finish_tip_alert(
    pool: &PgPool,
    bot_id: i64,
    id: i64,
    lease: chrono::DateTime<chrono::Utc>,
) -> AppResult<bool> {
    let done = sqlx::query(
        "UPDATE support_star_tips
         SET owner_alert_after = NULL
         WHERE bot_id = $1 AND id = $2 AND owner_alert_after = $3",
    )
    .bind(bot_id)
    .bind(id)
    .bind(lease)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(done == 1)
}

pub async fn recent_receipts(
    pool: &PgPool,
    bot_id: i64,
    user_id: i64,
) -> AppResult<Vec<(i64, i32, bool)>> {
    Ok(sqlx::query_as(
        "SELECT id, amount, refunded_at IS NOT NULL FROM support_star_tips
        WHERE bot_id = $1 AND user_id = $2 AND paid_at IS NOT NULL
        ORDER BY paid_at DESC LIMIT 5",
    )
    .bind(bot_id)
    .bind(user_id)
    .fetch_all(pool)
    .await?)
}

// Release abandoned reservations after a crash. Telegram refunds the original charge only.
pub async fn reserve_refund(
    pool: &PgPool,
    bot_id: i64,
    receipt_id: i64,
) -> AppResult<Option<(i64, String)>> {
    Ok(sqlx::query_as(
        "UPDATE support_star_tips SET refund_reserved_at = now()
        WHERE bot_id = $1 AND id = $2 AND paid_at IS NOT NULL AND refunded_at IS NULL
          AND (refund_reserved_at IS NULL OR refund_reserved_at < now() - interval '10 minutes')
        RETURNING user_id, telegram_payment_charge_id",
    )
    .bind(bot_id)
    .bind(receipt_id)
    .fetch_optional(pool)
    .await?)
}

pub async fn mark_refunded(
    pool: &PgPool,
    bot_id: i64,
    user_id: i64,
    charge_id: &str,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE support_star_tips SET refunded_at = now(), refund_reserved_at = NULL
        WHERE bot_id = $1 AND user_id = $2 AND telegram_payment_charge_id = $3
          AND paid_at IS NOT NULL AND refunded_at IS NULL",
    )
    .bind(bot_id)
    .bind(user_id)
    .bind(charge_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn needs_reconciliation(pool: &PgPool, bot_id: i64) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM support_star_tips
        WHERE bot_id = $1 AND checkout_query_id IS NOT NULL AND refunded_at IS NULL)",
    )
    .bind(bot_id)
    .fetch_one(pool)
    .await?)
}

pub async fn refund_preview(
    pool: &PgPool,
    bot_id: i64,
    id: i64,
) -> AppResult<Option<(i64, i32, chrono::DateTime<chrono::Utc>)>> {
    Ok(sqlx::query_as(
        "SELECT user_id, amount, paid_at FROM support_star_tips
        WHERE bot_id = $1 AND id = $2 AND paid_at IS NOT NULL AND refunded_at IS NULL",
    )
    .bind(bot_id)
    .bind(id)
    .fetch_optional(pool)
    .await?)
}
