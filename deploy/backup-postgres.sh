#!/usr/bin/env bash
# Logical PostgreSQL 17 backup script for nvme -> vault (Restic) integration.
# Usage: BACKUP_DIR=/var/backups/slovobot ./deploy/backup-postgres.sh
set -euo pipefail

BACKUP_DIR="${BACKUP_DIR:-/var/backups/slovobot}"
COMPOSE_FILE="${COMPOSE_FILE:-docker-compose.yml}"
PG_USER="${POSTGRES_USER:-slovobot}"
PG_DB="${POSTGRES_DB:-slovobot}"
RETENTION_DAYS="${RETENTION_DAYS:-7}"

mkdir -p "$BACKUP_DIR"
STAMP="$(date -u +%Y%m%dT%H%M%SZ)"
OUT_FILE="${BACKUP_DIR}/slovobot-${STAMP}.sql.gz"
TMP_FILE="${OUT_FILE}.tmp"

docker compose -f "$COMPOSE_FILE" exec -T postgres \
  pg_dump -U "$PG_USER" -d "$PG_DB" --format=plain --no-owner --no-privileges \
  | gzip -9 > "$TMP_FILE"

mv "$TMP_FILE" "$OUT_FILE"
chmod 600 "$OUT_FILE"

find "$BACKUP_DIR" -type f -name 'slovobot-*.sql.gz' -mtime "+${RETENTION_DAYS}" -delete
echo "Backup written: $OUT_FILE"
