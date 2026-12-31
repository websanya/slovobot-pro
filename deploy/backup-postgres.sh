#!/usr/bin/env bash
# Logical PostgreSQL 19 backup script (supports optional `age` encryption and off-host sync).
# Usage:
#   BACKUP_DIR=/var/backups/slovobot ./deploy/backup-postgres.sh
#   BACKUP_AGE_RECIPIENT=age1... BACKUP_DIR=/var/backups/slovobot ./deploy/backup-postgres.sh
set -euo pipefail
umask 077

BACKUP_DIR="${BACKUP_DIR:-/var/backups/slovobot}"
COMPOSE_FILE="${COMPOSE_FILE:-docker-compose.yml}"
RETENTION_DAYS="${RETENTION_DAYS:-7}"
BACKUP_AGE_RECIPIENT="${BACKUP_AGE_RECIPIENT:-}"

if [[ ! "$RETENTION_DAYS" =~ ^[0-9]+$ ]]; then
  echo "ERROR: RETENTION_DAYS must be a non-negative integer, got: $RETENTION_DAYS" >&2
  exit 1
fi

mkdir -p "$BACKUP_DIR"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
OUT_FILE="${BACKUP_DIR}/slovobot-${STAMP}.sql.gz"
TMP_FILE="${OUT_FILE}.tmp"
ENC_TMP_FILE="${OUT_FILE}.age.tmp"

cleanup() {
  rm -f "$TMP_FILE" "$ENC_TMP_FILE"
}
trap cleanup EXIT

# Wait briefly for Postgres readiness in case compose just recreated the container.
pg_ready=0
for _ in $(seq 1 30); do
  if docker compose -f "$COMPOSE_FILE" exec -T postgres sh -c 'exec pg_isready -q -U "$POSTGRES_USER" -d "$POSTGRES_DB"' </dev/null >/dev/null 2>&1; then
    pg_ready=1
    break
  fi
  sleep 1
done
if [ "$pg_ready" -ne 1 ]; then
  echo "ERROR: PostgreSQL did not become ready within 30s" >&2
  exit 1
fi

# Use the container's own POSTGRES_USER / POSTGRES_DB so cron runs never drift from .env.
# Close stdin (</dev/null) so `docker compose exec -T` never drains a caller's SSH/loop stdin.
if [ -n "$BACKUP_AGE_RECIPIENT" ]; then
  if [[ ! "$BACKUP_AGE_RECIPIENT" =~ ^age1[0-9a-z]+$ ]]; then
    echo "ERROR: BACKUP_AGE_RECIPIENT must be a valid age1 public key" >&2
    exit 1
  fi
  if ! command -v age >/dev/null 2>&1; then
    echo "ERROR: BACKUP_AGE_RECIPIENT is set but 'age' binary is not installed" >&2
    exit 1
  fi
  # Stream pg_dump -> gzip -> age directly so plaintext backup never touches disk.
  docker compose -f "$COMPOSE_FILE" exec -T postgres \
    sh -c 'exec pg_dump -U "$POSTGRES_USER" -d "$POSTGRES_DB" --format=plain --no-owner --no-privileges' \
    </dev/null \
    | gzip -9 \
    | age -r "$BACKUP_AGE_RECIPIENT" -o "$ENC_TMP_FILE"
  if [ ! -s "$ENC_TMP_FILE" ]; then
    echo "ERROR: Encrypted PostgreSQL backup archive is empty" >&2
    exit 1
  fi
  OUT_FILE="${OUT_FILE}.age"
  mv "$ENC_TMP_FILE" "$OUT_FILE"
else
  docker compose -f "$COMPOSE_FILE" exec -T postgres \
    sh -c 'exec pg_dump -U "$POSTGRES_USER" -d "$POSTGRES_DB" --format=plain --no-owner --no-privileges' \
    </dev/null \
    | gzip -9 > "$TMP_FILE"

  if [ ! -s "$TMP_FILE" ] || ! gzip -t "$TMP_FILE"; then
    echo "ERROR: PostgreSQL backup archive failed integrity check" >&2
    exit 1
  fi
  mv "$TMP_FILE" "$OUT_FILE"
fi
chmod 600 "$OUT_FILE"

find "$BACKUP_DIR" -maxdepth 1 -type f \( -name 'slovobot-*.sql.gz' -o -name 'slovobot-*.sql.gz.age' \) -mtime "+${RETENTION_DAYS}" -delete
echo "Backup written: $OUT_FILE"
