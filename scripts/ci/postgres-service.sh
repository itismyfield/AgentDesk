#!/usr/bin/env bash
set -euo pipefail

command="${1:-start}"
image="${POSTGRES_SERVICE_IMAGE:-postgres:17}"
image_archive="${POSTGRES_SERVICE_IMAGE_ARCHIVE:-}"
container="${POSTGRES_SERVICE_CONTAINER:-agentdesk-postgres}"
port="${POSTGRES_SERVICE_PORT:-5432}"
password="${POSTGRES_SERVICE_PASSWORD:-postgres}"
pull_attempts="${POSTGRES_SERVICE_PULL_ATTEMPTS:-3}"
ready_timeout="${POSTGRES_SERVICE_READY_TIMEOUT_SECS:-60}"

log() {
  printf '[postgres-service] %s\n' "$*"
}

gha_error() {
  local title="$1"
  local message="$2"
  printf '::error title=%s::%s\n' "$title" "$message"
}

is_positive_int() {
  [[ "$1" =~ ^[1-9][0-9]*$ ]]
}

require_positive_int() {
  local name="$1"
  local value="$2"

  if ! is_positive_int "$value"; then
    gha_error "Invalid Postgres service configuration" "${name} must be a positive integer; got '${value}'."
    exit 64
  fi
}

require_runner_isolation() {
  if [[ "${RUNNER_ENVIRONMENT:-}" == self-hosted && ( "$port" == 5432 || "$container" == agentdesk-postgres ) ]]; then
    gha_error "Missing isolated Postgres configuration" "Self-hosted runners require a dedicated POSTGRES_SERVICE_PORT and POSTGRES_SERVICE_CONTAINER."
    exit 64
  fi
}

require_docker() {
  if ! command -v docker >/dev/null 2>&1; then
    gha_error "Docker unavailable" "Postgres CI service requires docker on the runner."
    exit 69
  fi

  if ! docker info >/dev/null 2>&1; then
    gha_error "Docker daemon unavailable" "Postgres CI service could not contact the docker daemon."
    exit 69
  fi
}

pull_image() {
  local attempt=1
  local delay=5
  local candidate
  local candidates=("$image")
  if [[ "$image" != */* ]]; then
    local defaults="mirror.gcr.io/library/$image public.ecr.aws/docker/library/$image"
    local fallbacks="${POSTGRES_SERVICE_IMAGE_FALLBACKS-$defaults}"
    local -a mirrors
    read -r -a mirrors <<< "${fallbacks//,/ }"
    if (( ${#mirrors[@]} )); then
      candidates+=("${mirrors[@]}")
    fi
  fi

  while (( attempt <= pull_attempts )); do
    for candidate in "${candidates[@]}"; do
      log "pulling ${candidate} (attempt ${attempt}/${pull_attempts})"
      if [[ "$candidate" != -* ]] && docker pull "$candidate"; then
        image="$candidate"
        return 0
      fi
    done

    if (( attempt < pull_attempts )); then
      log "image pull failed; retrying in ${delay}s"
      sleep "$delay"
      delay=$((delay * 2))
    fi

    attempt=$((attempt + 1))
  done

  gha_error \
    "Postgres service image pull failed" \
    "Unable to pull ${image} after ${pull_attempts} attempts. This is CI runner/image registry infrastructure, not an AgentDesk test failure."
  return 70
}

start_container() {
  local container_id

  docker rm -fv "$container" >/dev/null 2>&1 || true

  log "starting ${container} from ${image} on 127.0.0.1:${port}"
  # Disposable test DB (#8464): RAM data dir and no durability, so parallel CI jobs do not saturate the runner disk.
  if ! container_id="$(
    docker run \
      --detach \
      --name "$container" \
      --env POSTGRES_USER=postgres \
      --env POSTGRES_PASSWORD="$password" \
      --env POSTGRES_DB=postgres \
      --publish "127.0.0.1:${port}:5432" \
      --tmpfs /var/lib/postgresql/data:rw,size=4g \
      "$image" \
      -c fsync=off \
      -c synchronous_commit=off \
      -c full_page_writes=off
  )"; then
    gha_error \
      "Postgres service container start failed" \
      "Unable to start ${container} from ${image}. This is CI service startup infrastructure, not an AgentDesk test failure."
    return 71
  fi

  log "started container ${container_id}"
}

wait_until_ready() {
  local elapsed=0

  # The image's initialization server only accepts Unix socket connections.
  while ! docker exec "$container" pg_isready -h 127.0.0.1 -U postgres -d postgres >/dev/null 2>&1; do
    if (( elapsed >= ready_timeout )); then
      log "container logs from failed startup:"
      docker logs "$container" || true
      gha_error \
        "Postgres service startup failed" \
        "Container ${container} from ${image} did not become ready within ${ready_timeout}s. This is CI service startup infrastructure, not an AgentDesk test failure."
      return 71
    fi

    sleep 2
    elapsed=$((elapsed + 2))
  done

  log "Postgres is ready"
}

load_image_archive() {
  if [[ -z "$image_archive" || ! -e "$image_archive" ]]; then
    return 1
  fi

  if [[ ! -s "$image_archive" ]]; then
    log "cached image archive ${image_archive} is empty; removing and falling back to pull"
    rm -f "$image_archive"
    return 1
  fi

  if ! command -v zstd >/dev/null 2>&1; then
    log "zstd unavailable; skipping cached image archive ${image_archive}"
    return 1
  fi

  log "loading cached image ${image} from ${image_archive}"
  if zstd -dc "$image_archive" | docker load; then
    return 0
  fi

  log "cached image archive ${image_archive} failed to load; removing and falling back to pull"
  rm -f "$image_archive"
  return 1
}

save_image_archive() {
  if [[ -z "$image_archive" ]]; then
    return 0
  fi

  if ! command -v zstd >/dev/null 2>&1; then
    log "zstd unavailable; skipping image archive save to ${image_archive}"
    return 0
  fi

  local archive_dir tmp_archive
  archive_dir="$(dirname "$image_archive")"
  mkdir -p "$archive_dir"
  tmp_archive="${image_archive}.tmp.$$"
  rm -f "$tmp_archive"

  log "saving image ${image} to ${image_archive}"
  if docker save "$image" | zstd -1 -T0 -q -o "$tmp_archive"; then
    mv -f "$tmp_archive" "$image_archive"
  else
    log "failed to save image archive to ${image_archive}; continuing without cache"
    rm -f "$tmp_archive"
  fi
}

ensure_image() {
  local requested_image="$image"

  if load_image_archive; then
    return 0
  fi

  pull_image

  if [[ -n "$image_archive" ]]; then
    if [[ "$image" != "$requested_image" ]]; then
      log "tagging ${image} as ${requested_image}"
      docker tag "$image" "$requested_image"
      image="$requested_image"
    fi
    save_image_archive
  fi
}

start_service() {
  require_runner_isolation
  require_positive_int POSTGRES_SERVICE_PULL_ATTEMPTS "$pull_attempts"
  require_positive_int POSTGRES_SERVICE_READY_TIMEOUT_SECS "$ready_timeout"
  require_docker
  ensure_image
  start_container
  wait_until_ready
}

stop_service() {
  require_runner_isolation
  if ! command -v docker >/dev/null 2>&1; then
    log "docker unavailable; skipping cleanup"
    return 0
  fi

  if ! docker info >/dev/null 2>&1; then
    log "docker daemon unavailable; skipping cleanup"
    return 0
  fi

  log "stopping ${container}"
  docker rm -fv "$container" >/dev/null 2>&1 || true
}

case "$command" in
  start)
    start_service
    ;;
  stop)
    stop_service
    ;;
  *)
    echo "Usage: $0 {start|stop}" >&2
    exit 64
    ;;
esac
