#!/usr/bin/env bash
set -euo pipefail

repo_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
test_dir="$(mktemp -d "${TMPDIR:-/tmp}/slovobot-restore.XXXXXXXX")"
trap 'rm -rf -- "$test_dir"' EXIT
cp "$repo_dir/docker-compose.yml" "$test_dir/compose.yml"
cd "$test_dir"

restore_project_name="slovobot-restore-$(printf '%s' "${test_dir##*.}" | tr '[:upper:]' '[:lower:]')"
export COMPOSE_PROJECT_NAME="$restore_project_name"
export COMPOSE_FILE=compose.yml
export POSTGRES_USER=slovobot POSTGRES_DB=slovobot_source POSTGRES_PASSWORD=restore-test
export TELOXIDE_TOKEN=unused BACKUP_DIR="$test_dir/backups" RETENTION_DAYS=7

cleanup() {
  local status=0
  docker compose down --volumes || status=$?
  rm -rf -- "$test_dir"
  return "$status"
}
trap 'cleanup || exit 1' EXIT

docker compose up -d --wait --wait-timeout 120 postgres
pg=(docker compose exec -T postgres)
psql=("${pg[@]}" psql -X -v ON_ERROR_STOP=1 -U "$POSTGRES_USER")

cat "$repo_dir"/migrations/*.sql | "${psql[@]}" -d "$POSTGRES_DB" --single-transaction -f -
"${psql[@]}" -d "$POSTGRES_DB" <<'SQL'
INSERT INTO chats (chat_id, chat_type) VALUES (-100, 'supergroup');
INSERT INTO messages (chat_id, message_id, text, created_at)
VALUES (-100, 1, 'Тест восстановления', '2026-01-01T00:00:00Z');
INSERT INTO anek_cache (content_hash, body, category)
VALUES ('restore-test', 'Тест категории', 'fresh');
SQL

"$repo_dir/deploy/backup-postgres.sh"
dumps=("$BACKUP_DIR"/slovobot-*.sql.gz)
[[ ${#dumps[@]} == 1 && -f ${dumps[0]} ]]

"${pg[@]}" createdb -U "$POSTGRES_USER" -T template0 slovobot_restored </dev/null
gzip -dc "${dumps[0]}" | "${psql[@]}" -d slovobot_restored --single-transaction -f -

restored="$("${psql[@]}" -d slovobot_restored -At <<'SQL'
SELECT count(*)
FROM chats JOIN messages USING (chat_id)
WHERE chat_id = -100 AND chat_type = 'supergroup' AND message_id = 1
  AND text = 'Тест восстановления' AND messages.created_at = '2026-01-01T00:00:00Z'
  AND EXISTS (
      SELECT FROM anek_cache
      WHERE content_hash = 'restore-test' AND body = 'Тест категории' AND category = 'fresh'
  );
SQL
)"
if [[ "$restored" != 1 ]]; then
  echo 'ERROR: PostgreSQL restore did not recover the expected fixture data' >&2
  exit 1
fi
echo 'PostgreSQL backup restored and fixture data verified'
