#!/usr/bin/env bash
# Starts the Postgres with pgvector that the tests use on a GitHub runner and
# puts its address into the job's environment. ci.yml calls it in the ubuntu
# test leg and in the stress job; the comment at the test leg's step says why
# it is a plain `docker run` and why the extension is created first.
set -euo pipefail
docker run -d --name pg \
  -e POSTGRES_PASSWORD=crystalline \
  -e POSTGRES_DB=crystalline_test \
  -p 5432:5432 \
  pgvector/pgvector:1.0.0-pg17-bookworm
for _ in $(seq 1 60); do
  if docker exec pg pg_isready -h 127.0.0.1 -U postgres -d crystalline_test >/dev/null 2>&1; then
    break
  fi
  sleep 1
done
if ! docker exec pg pg_isready -h 127.0.0.1 -U postgres -d crystalline_test; then
  docker logs pg
  echo "::error::postgres was not ready after 60 s"
  exit 1
fi
docker exec -e PGPASSWORD=crystalline pg \
  psql -h 127.0.0.1 -U postgres -d crystalline_test -v ON_ERROR_STOP=1 \
  -c "CREATE EXTENSION IF NOT EXISTS vector;"
echo "CRYSTALLINE_TEST_POSTGRES_URL=postgres://postgres:crystalline@localhost:5432/crystalline_test" >>"$GITHUB_ENV"
