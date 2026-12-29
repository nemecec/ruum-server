# syntax=docker/dockerfile:1.7
# ruum-server for staging and production (plan 6.1). Built by .github/workflows/images.yml on
# GitHub (amd64), never on the build server. Runtime: distroless, non-root, no shell.
FROM rust:1.99-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY contracts contracts
COPY migrations migrations
COPY third_party third_party
COPY gallery gallery
ENV CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=always
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p ruum-server && \
    install -D -m 0755 target/release/ruum-server /out/ruum-server

# pg_dump 17 for the export of a customer database (card DS-4; crates/ruum-dbengine export.rs): the
# client, and the libraries that it needs and that distroless does not have, from the packages of Debian 12
# and PostgreSQL. ruum-server-pg-dump.sh also takes the record of each package, so that the scan
# knows it, and its licence.
FROM postgres:17.12-bookworm@sha256:b05ed042e6779f57c6a9b67eb475035c254a7ac8b6dfb1280491aa5bd83da3b8 AS pgdump
COPY deploy/images/ruum-server-pg-dump.sh /tmp/collect.sh
RUN bash /tmp/collect.sh /out

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=pgdump /out/ /
ENV RUUM_PG_DUMP=/usr/lib/postgresql/17/bin/pg_dump
# The build stops here when a library is missing.
RUN ["/usr/lib/postgresql/17/bin/pg_dump", "--version"]
COPY --from=build /out/ruum-server /app/ruum-server
COPY migrations /app/migrations
ENV RUUM_MIGRATIONS_DIR=/app/migrations RUUM_BIND=0.0.0.0:8491 RUUM_DAV_BIND=0.0.0.0:8492
COPY gallery /app/gallery
ENV RUUM_GALLERY_DIR=/app/gallery
# This server registers apps and builds at the egress proxies' TLS control port (card EGRESS-1). The
# chart is always the one of the deploy controller, so on a rollback ops/deploy-chart.sh reads this
# label: an image without it refuses the settings of that port and would not start.
LABEL space.ruum.egress-control="tls"
# This server knows the data cluster as it is now: behind the pooler (card DATA-STG), with the app roles of
# card DB-GATE and with pg_dump. k8s/apply-data.sh turns the databases on only when the live release and the
# one a rollback goes to have this label. Give it a new value when an older server must not run next to
# the data cluster.
LABEL space.ruum.data-cluster="pooler-2"
USER 65532:65532
EXPOSE 8491 8492 8493
ENTRYPOINT ["/app/ruum-server"]
