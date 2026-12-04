#!/usr/bin/env sh
set -eu

REPO="${1:-${REPO:-}}"
BRANCH="${BRANCH:-main}"
DIR="${DIR:-rs-dl-bot}"

if [ -z "$REPO" ]; then
  echo "Usage: $0 <owner/repo>" >&2
  echo "   or: REPO=<owner/repo> sh setup.sh" >&2
  exit 1
fi

BASE_URL="https://raw.githubusercontent.com/${REPO}/${BRANCH}"
REPO_LOWER=$(printf '%s' "$REPO" | tr '[:upper:]' '[:lower:]')

mkdir -p "$DIR/data" "$DIR/cookies"
cd "$DIR"

for file in Makefile docker-compose.yml .env.example; do
  curl -fsSL "${BASE_URL}/${file}" -o "$file"
done

if [ ! -f .env ]; then
  cp .env.example .env
  printf '\nRS_DL_BOT_IMAGE=ghcr.io/%s:latest\n' "$REPO_LOWER" >> .env
fi

echo "Done in $(pwd)."
echo "1. Edit .env (BOT_TOKEN, ALLOWED_CHATS/ALLOWED_USERS, TELEGRAM_API_ID, TELEGRAM_API_HASH)"
echo "2. Optional: put cookies/*.txt into $(pwd)/cookies"
echo "3. Run: make u"
