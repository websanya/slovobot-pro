#!/usr/bin/env bash
# Logical PostgreSQL 19 backup script (ready for off-host Restic/Borg/S3 sync).
# Usage: BACKUP_DIR=/var/backups/slovobot ./deploy/backup-postgres.sh
set -euo pipefail
umask 077

BACKUP_DIR="${BACKUP_DIR:-/var/backups/slovobot}"
COMPOSE_FILE="${COMPOSE_FILE:-docker-compose.yml}"
RETENTION_DAYS="${RETENTION_DAYS:-7}"

if [[ ! "$RETENTION_DAYS" =~ ^[0-9]+$ ]]; then
  echo "ERROR: RETENTION_DAYS must be a non-negative integer, got: $RETENTION_DAYS" >&2
  exit 1
fi

mkdir -p "$BACKUP_DIR"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
OUT_FILE="${BACKUP_DIR}/slovobot-${STAMP}.sql.gz"
TMP_FILE="${OUT_FILE}.tmp"

cleanup() {
  rm -f "$TMP_FILE"
}
trap cleanup EXIT

# Use the container's own POSTGRES_USER / POSTGRES_DB so cron runs never drift from .env.
# Close stdin (</dev/null) so `docker compose exec -T` never drains a caller's SSH/loop stdin.
docker compose -f "$COMPOSE_FILE" exec -T postgres \
  sh -c 'exec pg_dump -U "$POSTGRES_USER" -d "$POSTGRES_DB" --format=plain --no-owner --no-privileges' \
  </dev/null \
  | gzip -9 > "$TMP_FILE"

if [ ! -s "$TMP_FILE" ] || ! gzip -t "$TMP_FILE"; then
  echo "ERROR: PostgreSQL backup archive failed integrity check" >&2
  exit 1
fi

mv "$TMP_FILE" "$OUT_FILE"
chmod 600 "$OUT_FILE"

find "$BACKUP_DIR" -maxdepth 1 -type f -name 'slovobot-*.sql.gz' -mtime "+${RETENTION_DAYS}" -delete
echo "Backup written: $OUT_FILE"
