# The web interface. Its build output (ui_dist) is not in the repository, so the image
# builds it. Dependencies are installed from the lockfile in a layer of their own, which
# is reused until package-lock.json changes.
FROM node:22-bookworm-slim AS ui
WORKDIR /app/web-ui
COPY web-ui/package.json web-ui/package-lock.json ./
RUN npm ci
COPY web-ui/ ./
# Vite writes to ../ui_dist, which is /app/ui_dist here.
RUN npm run build

FROM rust:1.96-bookworm AS builder

# Build offline against the committed .sqlx query caches, so no database is needed.
ENV SQLX_OFFLINE=true
WORKDIR /app
COPY . .
RUN cargo build --release -p arbiter-node

FROM debian:bookworm-slim

ARG VCS_REF=unknown

LABEL org.opencontainers.image.title="Arbiter" \
      org.opencontainers.image.description="Distributed job scheduler (Rust + Axum)" \
      org.opencontainers.image.source="https://github.com/Axmouth/arbiter" \
      org.opencontainers.image.revision="${VCS_REF}" \
      org.opencontainers.image.licenses="MIT"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl tini \
    && rm -rf /var/lib/apt/lists/*

# The api role serves the interface from ui_dist in the working directory.
WORKDIR /app
COPY --from=builder /app/target/release/arbiter-node /usr/local/bin/arbiter-node
COPY --from=ui /app/ui_dist /app/ui_dist

# Node identity (UUID + crypto keys) is persisted here.
VOLUME ["/data"]
EXPOSE 8080

# Healthy means the API answers. A node started without the api role has nothing to ask,
# so the check passes for it. It reads the role from ARBITER_ROLES_API only: a node whose
# api role is turned off in a config file instead needs the check disabled where the
# container is run (docker run --no-healthcheck, or healthcheck: disable: true in compose).
HEALTHCHECK --interval=30s --timeout=3s --start-period=20s --retries=3     CMD [ "${ARBITER_ROLES_API:-true}" = "false" ]         || curl -fsS "http://localhost:${ARBITER_API_PORT:-8080}/health" > /dev/null         || exit 1

# One binary, one image. A container picks its roles via env, e.g.
# ARBITER_ROLES_API=false ARBITER_ROLES_SCHEDULER=false (a worker-only node),
# or leave them unset for an all-in-one node (all roles on).
#
# tini runs as the container's first process and starts the node under it. A job's
# command can leave processes behind that outlive it: when a run is killed (its timeout,
# or the node stopping) the command's own children die with it but are orphaned first,
# and orphans are handed to the first process, which has to collect them. The node does
# not, so without tini each one stays in the process table until the container ends.
# tini also passes the stop signal on to the node, which then waits for its runs (see
# worker.shutdown_grace_secs).
ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["arbiter-node"]
