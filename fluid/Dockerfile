# Fluid, the browser UI for Crystalline: a Node stage that builds the static
# bundle and an nginx stage that serves it and forwards the JSON API to a
# Crystalline daemon.
#
# The build context is this folder, not the repository root, because nothing
# outside it is needed:
#
#   docker build -f fluid/Dockerfile -t ghcr.io/jordiboehme/crystalline-fluid fluid/
#
# Fluid is a static bundle. It holds no state, talks to exactly one upstream
# and is safe to run in as many replicas as a deployment wants.

# Pinned to the platform doing the building rather than the one being built
# for. What this stage produces is a static bundle - the same bytes for every
# architecture - so building it under emulation for a second platform would
# cost minutes of QEMU to arrive at an identical dist/. Only the nginx stage
# below is built per platform.
FROM --platform=$BUILDPLATFORM node:26-alpine AS build

WORKDIR /app

# Corepack is no longer part of the Node distribution (dropped for Node 25 and
# later), so the node image no longer ships it. Installing it from npm keeps
# the pnpm version pinned in exactly one place - the "packageManager" field in
# package.json - which is what corepack reads to decide what to fetch. The
# prompt it would otherwise raise before downloading has no answer in a build.
ENV COREPACK_ENABLE_DOWNLOAD_PROMPT=0
#
# Both registry fetches retry (5 tries, waiting 5, 10, 20 and 40 s): one slow
# npm answer failed the v0.29.0 release. The pinned pnpm is fetched after the
# COPY below, because only then is the packageManager field in sight.
RUN for wait in 5 10 20 40 stop; do \
      npm install --global corepack@0.36.0 && break; \
      [ "$wait" != stop ] || { echo "::error::npm install corepack failed after 5 tries"; exit 1; }; \
      sleep "$wait"; \
    done \
    && corepack enable pnpm

# The manifest, the lockfile and the workspace file (pnpm reads overrides
# from it, and a frozen install fails if the lockfile records overrides the
# visible config does not declare) on their own first, so the install layer
# is rebuilt only when the dependencies actually change and not on every
# edit to a source file. The patches the workspace file names come with them,
# since the install applies them.
COPY package.json pnpm-lock.yaml pnpm-workspace.yaml ./
COPY patches ./patches
RUN for wait in 5 10 20 40 stop; do \
      pnpm --version && break; \
      [ "$wait" != stop ] || { echo "::error::pnpm download through corepack failed after 5 tries"; exit 1; }; \
      sleep "$wait"; \
    done \
    && pnpm install --frozen-lockfile

COPY . .
RUN pnpm build

FROM nginx:stable-alpine AS runtime

LABEL org.opencontainers.image.title="Crystalline Fluid" \
      org.opencontainers.image.description="The browser UI for a Crystalline instance" \
      org.opencontainers.image.source="https://github.com/jordiboehme/crystalline" \
      org.opencontainers.image.licenses="MPL-2.0"

# Where the Crystalline daemon answers, as host:port. The nginx image's own
# entrypoint runs envsubst over /etc/nginx/templates/*.template at every
# container start, so this value is baked into the served config then; see the
# template for what that means for a DNS change. The filter keeps envsubst to
# CRYSTALLINE_-prefixed names, so nginx's own $variables in the template reach
# nginx untouched.
#
# CRYSTALLINE_BASE_PATH serves the app under a path such as /crystalline. It
# is defined (empty) here because envsubst renders only defined names: an
# undefined one would stay in the config as literal text.
ENV CRYSTALLINE_UPSTREAM=crystalline:7411 \
    CRYSTALLINE_BASE_PATH= \
    NGINX_ENVSUBST_FILTER=^CRYSTALLINE_

# The name matters: rendered to /etc/nginx/conf.d/default.conf, it replaces
# the stock server block the image ships rather than being added beside it.
COPY nginx.conf.template /etc/nginx/templates/default.conf.template
COPY nginx/server-base-path.conf.template /etc/nginx/crystalline-base-path/server.conf.template
COPY nginx/index-base-path.conf.template /etc/nginx/crystalline-base-path/index.conf.template
COPY --chmod=0755 nginx/15-crystalline-base-path.sh /docker-entrypoint.d/15-crystalline-base-path.sh
COPY --from=build /app/dist /usr/share/nginx/html

EXPOSE 80

# The same surface a reader uses, probed from inside: the app's own index
# page. Shell form, since this image has one, and busybox wget is already
# present.
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD wget --spider -q http://127.0.0.1${CRYSTALLINE_BASE_PATH}/ || exit 1
