#!/usr/bin/env bash
# End-to-end test of the Matrix gateway: starts a throwaway Synapse in Docker,
# registers a bot, an allowed user (alice) and a stranger (mallory), logs the
# bot in, and runs examples/e2e.rs against the real gateway and model.
#
#   connectors/matrix/e2e/run.sh            # needs Docker and a configured model
#   E2E_KEEP=1 connectors/matrix/e2e/run.sh # keep the work dir and the server
#   E2E_RATE_LIMITS=synapse ...             # keep Synapse's default message rate
#                                           # limit, as on most real servers
#   E2E_BIN_DIR=target/release ...          # stage this built pair with the installer
#   E2E_CASE=progress ...                   # stop/restart cards with a local test model
#   E2E_CASE=jobs ...                       # scheduled jobs with a local test model
#   E2E_CASE=reminder ...                   # reminders asked for in plain words
#   E2E_CASE=interjection ...               # just the mid-task message and thread
#   E2E_CASE=memory ...                     # memory between the chat and the terminal
#   E2E_CASE=voice ...                      # a real voice app and encrypted Matrix audio.
#                                           # E2E_VOICE_APP: whisper (default), vosk or
#                                           # faster-whisper. E2E_VOICE_BIN and
#                                           # E2E_VOICE_MODEL: its program and model.
#                                           # E2E_SPEECH_APP=piper, E2E_SPEECH_BIN and
#                                           # E2E_SPEECH_MODEL: the same, for replies
set -euo pipefail
case "${E2E_CASE:-full}" in
  full|jobs|interjection|voice|memory|progress|reminder) ;;
  *) printf 'Unknown E2E_CASE: %s\n' "$E2E_CASE" >&2; exit 2 ;;
esac
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
WORK=${E2E_DIR:-$(mktemp -d -t ezh-e2e-XXXXXX)}
PORT=${E2E_PORT:-18008}
NAME=ezh-e2e-synapse-$$
IMAGE=${E2E_IMAGE:-matrixdotorg/synapse:latest}

cleanup() {
  if [ -z "${E2E_KEEP:-}" ]; then
    docker rm -f "$NAME" >/dev/null 2>&1 || true
    rm -rf "$WORK"
  else
    echo "kept: $WORK (server container $NAME)"
  fi
}
trap cleanup EXIT

echo "work dir: $WORK"
mkdir -p "$WORK/synapse" "$WORK/home" "$WORK/ws"
docker run --rm -v "$WORK/synapse:/data" -e UID="$(id -u)" -e GID="$(id -g)" \
  -e SYNAPSE_SERVER_NAME=localhost -e SYNAPSE_REPORT_STATS=no "$IMAGE" generate >/dev/null
# Relaxed rate limits on a test server (the generated file may lack a final newline).
if [ "${E2E_RATE_LIMITS:-}" != synapse ]; then
  printf '\nrc_message: {per_second: 1000, burst_count: 1000}\n' >> "$WORK/synapse/homeserver.yaml"
fi
cat >> "$WORK/synapse/homeserver.yaml" <<YAML

rc_login:
  address: {per_second: 1000, burst_count: 1000}
  account: {per_second: 1000, burst_count: 1000}
  failed_attempts: {per_second: 1000, burst_count: 1000}
rc_joins:
  local: {per_second: 1000, burst_count: 1000}
  remote: {per_second: 1000, burst_count: 1000}
rc_invites:
  per_room: {per_second: 1000, burst_count: 1000}
  per_user: {per_second: 1000, burst_count: 1000}
  per_issuer: {per_second: 1000, burst_count: 1000}
rc_key_requests: {per_second: 1000, burst_count: 1000}
YAML
docker run -d --name "$NAME" -v "$WORK/synapse:/data" -e UID="$(id -u)" -e GID="$(id -g)" \
  -p "127.0.0.1:$PORT:8008" "$IMAGE" >/dev/null
printf "waiting for Synapse"
for _ in $(seq 1 60); do
  if curl -fsS "http://127.0.0.1:$PORT/health" >/dev/null 2>&1; then break; fi
  printf "."; sleep 1
done
echo
for u in ezbot alice mallory; do
  docker exec "$NAME" register_new_matrix_user -c /data/homeserver.yaml -u "$u" -p "$u-pass-123" --no-admin http://localhost:8008 >/dev/null
done

cd "$ROOT"
if [ -n "${E2E_BIN_DIR:-}" ]; then
  cargo build --locked -p ezharness-matrix --example e2e -q
else
  cargo build --locked --workspace --bins --examples -q
fi
./install --bin-dir "$WORK/bin" --from-dir "${E2E_BIN_DIR:-target/debug}"
if [[ "${E2E_CASE:-full}" != jobs && "${E2E_CASE:-full}" != voice && "${E2E_CASE:-full}" != progress && -f "$ROOT/.env" ]]; then
  # The model settings for the gateway (never printed).
  set -a
  . "$ROOT/.env"
  set +a
fi
export EZHARNESS_HOME="$WORK/home"
EZHARNESS_MATRIX_PASSWORD=ezbot-pass-123 "$WORK/bin/ezharness-matrix" login --homeserver "http://127.0.0.1:$PORT" --user ezbot
( cd "$WORK/ws" && git init -q && echo "# e2e workspace" > README.md && git add . && git -c user.email=e2e@localhost -c user.name=e2e commit -qm init )
args=(target/debug/examples/e2e "http://127.0.0.1:$PORT" "$WORK" "$WORK/bin/ezharness")
case "${E2E_CASE:-full}" in
  progress) python3 -B connectors/matrix/e2e/progress_model.py "$WORK" "${args[@]}" ;;
  jobs) python3 -B connectors/matrix/e2e/jobs_model.py "$WORK" "${args[@]}" ;;
  voice) python3 -B connectors/matrix/e2e/voice_model.py "$WORK" "${args[@]}" ;;
  *) "${args[@]}" ;;
esac
