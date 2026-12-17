# syntax=docker/dockerfile:1
# Pagella 应用镜像（0.6.4，规格见设计方案 v11 第 23.5.1 节）
# 多阶段：rust:1-bookworm 构建 → debian:bookworm-slim 运行（glibc 与构建基一致）；运行时非 root（uid 1000）。
# 构建：docker build -t pagella:0.6.4 .
# 运行时依赖：libvips42、ca-certificates。

ARG APP_VERSION=0.6.4
ARG GIT_SHA=unknown

# ---------------------------------------------------------------------------
# 构建阶段
# ---------------------------------------------------------------------------
FROM rust:1-bookworm AS builder
ARG APP_VERSION
ARG GIT_SHA
WORKDIR /src

# libvips 开发头（媒体转码 FFI）；不装 Node、不装编译器之外的工具
RUN apt-get update \
 && apt-get install -y --no-install-recommends pkg-config libvips-dev \
 && rm -rf /var/lib/apt/lists/*

# 先拷清单与源码（crates/ 为整个 workspace；migrations/ 编译期由 core 的 build.rs 引用）
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY migrations ./migrations
COPY share ./share
COPY wit ./wit

# release 档：opt-level=3、lto=fat、codegen-units=1、panic=abort、strip=symbols（见根 Cargo.toml）
RUN cargo build --release --locked --bin pagella --target-dir /build

# ---------------------------------------------------------------------------
# 运行阶段
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime
ARG APP_VERSION
ARG GIT_SHA

LABEL org.opencontainers.image.title="pagella" \
      org.opencontainers.image.description="Pagella 单机极致性能动态博客" \
      org.opencontainers.image.version="${APP_VERSION}" \
      org.opencontainers.image.revision="${GIT_SHA}" \
      org.opencontainers.image.source="https://github.com/izyw/pagella" \
      org.opencontainers.image.licenses="GPL-3.0-only"

RUN apt-get update \
 && apt-get install -y --no-install-recommends libvips42 ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd -g 1000 pagella \
 && useradd -u 1000 -g 1000 -M -s /usr/sbin/nologin -d /var/lib/pagella pagella \
 && mkdir -p /var/lib/pagella/media /var/lib/pagella/cache /var/lib/pagella/backup /var/lib/pagella/static \
             /etc/pagella /opt/pagella/share /usr/local/share/pagella \
 && chown -R pagella:pagella /var/lib/pagella /etc/pagella /opt/pagella

COPY --from=builder /build/release/pagella /usr/local/bin/pagella
COPY share/ /opt/pagella/share/
COPY etc/config.example.toml /etc/pagella/config.example.toml
COPY etc/config.example.toml /opt/pagella/share/config.example.toml
COPY deploy/docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh
COPY deploy/nginx-main.conf deploy/nginx.conf.tmpl deploy/nginx-https.conf.tmpl deploy/Caddyfile /usr/local/share/pagella/

RUN chmod 0755 /usr/local/bin/pagella /usr/local/bin/docker-entrypoint.sh \
 && chown pagella:pagella /etc/pagella/config.example.toml \
 && chmod 0640 /etc/pagella/config.example.toml

ENV PAGELLA_CONFIG=/etc/pagella/config.toml \
    PAGELLA_SHARE_DIR=/opt/pagella/share

WORKDIR /var/lib/pagella
EXPOSE 8787
USER pagella

HEALTHCHECK --interval=15s --timeout=3s --start-period=5s --retries=3 \
  CMD ["pagella", "health"]

ENTRYPOINT ["/usr/local/bin/docker-entrypoint.sh"]
CMD ["serve"]
