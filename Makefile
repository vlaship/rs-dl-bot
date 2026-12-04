.PHONY: update build restart stop logs update-tools u b r s l t

# Take the new image from CI, start it, follow the logs.
update:
	docker compose pull
	docker compose up -d
	docker compose logs -f

# Build the local image, start it, follow the logs.
build:
	docker compose build
	docker compose up -d
	docker compose logs -f

# Recreate the container (it reads .env and cookies again), follow the logs.
restart:
	docker compose up -d --force-recreate rs-dl-bot
	docker compose logs -f

# Stop and remove containers.
stop:
	docker compose down

# Follow bot logs.
logs:
	docker compose logs -f rs-dl-bot

# Update yt-dlp, gallery-dl, pot-provider, and curl_cffi inside the running container.
update-tools:
	docker compose exec rs-dl-bot pip3 install --break-system-packages --no-cache-dir -U "yt-dlp[default]" gallery-dl bgutil-ytdlp-pot-provider curl_cffi

u: update
b: build
r: restart
s: stop
l: logs
t: update-tools
