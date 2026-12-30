#!/usr/bin/env bash
# The site on Cloudflare Pages: site/site.sh build | preview | deploy   (deploy needs CLOUDFLARE_ACCOUNT_ID). Pushing does not deploy.
set -euo pipefail
cd "$(dirname "$0")"
HOST=attic.arunprakashg.com
build() { node build.mjs; for f in index.html index.md llms.txt og.jpg icon-192.png _headers 404.html robots.txt sitemap.xml .well-known/security.txt; do [ -e "dist/$f" ] || { echo "missing: $f"; exit 1; }; done; }
case ${1:-} in
build) build ;;
preview) build; exec npx -y wrangler@4 pages dev dist --port 8647 ;;
deploy)
	: "${CLOUDFLARE_ACCOUNT_ID:?name the Cloudflare account that owns the project}"; export CLOUDFLARE_ACCOUNT_ID WRANGLER_SEND_METRICS=false
	build; h=$(git rev-parse HEAD); d=false; [ -z "$(git status --porcelain)" ] || d=true
	npx -y wrangler@4 pages deploy dist --project-name attic-drive --branch main --commit-hash "$h" --commit-message "${h:0:7}" --commit-dirty=$d
	sleep 15; cf cache purge -z arunprakashg.com --force --body "{\"hosts\":[\"$HOST\"]}" >/dev/null 2>&1 || echo 'cache not cleared: purge the host by hand' ;;
*) sed -n 2p "$0"; exit 2 ;;
esac
