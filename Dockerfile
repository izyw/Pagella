# syntax=docker/dockerfile:1
# Pagella 单镜像（应用 + Nginx 反代合一）
#
# 一个镜像包含：
#   - Pagella 主程序（Rust 二进制，uid 1000 的 pagella 用户运行，仅监听 127.0.0.1:8787）
#   - Nginx 1.28.0 + ngx_brotli 动态模块 + HTTP/3（root master 绑 80/443，worker 为 nginx 用户）
#   - 入口脚本：渲染 nginx 模板 → 初始化/迁移 → 同时启动两个进程并转发信号
#
# 三段构建：
#   modules：debian:bookworm-slim 内取与运行基相同版本的 nginx 源码（校验 sha256），
#            再取固定 commit 的 ngx_brotli，以 --with-compat 动态模块方式编出
#            ngx_http_brotli_filter_module.so 与 ngx_http_brotli_static_module.so
#   builder：rust:1-bookworm 构建 release 版 pagella
#   runtime：官方 nginx:1.28.0-bookworm
#
# 构建期断言：nginx -V 必须含 --with-compat 与 --with-http_v3_module，两个 brotli 模块可加载，
# 内置主配置 + HTTP 模板渲染结果能通过 nginx -t（断言失败说明基础镜像策略变化，需改为同源码全量编译 nginx）。
#
# 构建需要访问：nginx.org（源码）、github.com（ngx_brotli）、crates.io（若未使用缓存）。
# 构建：docker build -t pagella:VERSION .

ARG NGINX_VERSION=1.28.0
ARG NGINX_SHA256=c6b5c6b086c0df9d3ca3ff5e084c1d0ef909e6038279c71c1c3e985f576ff76a
ARG NGX_BROTLI_COMMIT=53e0fb55f250f48fe80c0ddbf6c0f7103cdbaae1
ARG APP_VERSION=0.9.6
ARG GIT_SHA=unknown

# ---------------------------------------------------------------------------
# 阶段 1：编译 brotli 动态模块
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim AS modules
ARG NGINX_VERSION
ARG NGINX_SHA256
ARG NGX_BROTLI_COMMIT

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      ca-certificates curl git build-essential cmake libpcre2-dev zlib1g-dev libssl-dev \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /build

RUN curl -fsSL "https://nginx.org/download/nginx-${NGINX_VERSION}.tar.gz" -o nginx.tar.gz \
 && echo "${NGINX_SHA256}  nginx.tar.gz" | sha256sum -c - \
 && tar -xzf nginx.tar.gz

RUN git clone https://github.com/google/ngx_brotli.git \
 && cd ngx_brotli \
 && git checkout "${NGX_BROTLI_COMMIT}" \
 && git submodule update --init --recursive \
 && test "$(git rev-parse HEAD)" = "${NGX_BROTLI_COMMIT}" \
 && test -d deps/brotli

# 动态模块链接期需要 brotli 静态库（libbrotlienc.a / libbrotlicommon.a），
# ngx_brotli 的 config 约定它们位于 deps/brotli/out/（-L.../deps/brotli/c/../out）。
RUN cmake -S /build/ngx_brotli/deps/brotli -B /build/ngx_brotli/deps/brotli/out \
      -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DBROTLI_DISABLE_TESTS=ON \
 && cmake --build /build/ngx_brotli/deps/brotli/out -j"$(nproc)" \
 && ls -l /build/ngx_brotli/deps/brotli/out/libbrotlicommon.a /build/ngx_brotli/deps/brotli/out/libbrotlienc.a

RUN cd "nginx-${NGINX_VERSION}" \
 && ./configure --with-compat --add-dynamic-module=/build/ngx_brotli \
 && make -j"$(nproc)" modules \
 && cp objs/ngx_http_brotli_filter_module.so objs/ngx_http_brotli_static_module.so /build/ \
 && ls -l /build/ngx_http_brotli_filter_module.so /build/ngx_http_brotli_static_module.so

# ---------------------------------------------------------------------------
# 阶段 2：构建 Pagella 主程序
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
COPY themes ./themes
COPY plugins ./plugins
COPY wit ./wit

# release 档：opt-level=3、lto=fat、codegen-units=1、panic=abort、strip=symbols（见根 Cargo.toml）
RUN cargo build --release --locked --bin pagella --target-dir /build

# ---------------------------------------------------------------------------
# 阶段 3：运行镜像（nginx 基 + Pagella 二进制）
# ---------------------------------------------------------------------------
FROM nginx:${NGINX_VERSION}-bookworm
ARG NGINX_VERSION
ARG APP_VERSION
ARG GIT_SHA

LABEL org.opencontainers.image.title="pagella" \
      org.opencontainers.image.description="Pagella 单机极致性能动态博客（应用 + Nginx 反代合一）" \
      org.opencontainers.image.version="${APP_VERSION}" \
      org.opencontainers.image.revision="${GIT_SHA}" \
      org.opencontainers.image.source="https://github.com/izyw/pagella" \
      org.opencontainers.image.licenses="GPL-3.0-only"

RUN apt-get update \
 && apt-get install -y --no-install-recommends libvips42 ca-certificates curl openssl \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd -g 1000 pagella \
 && useradd -u 1000 -g 1000 -M -s /usr/sbin/nologin -d /opt/pagella pagella \
 && mkdir -p /opt/pagella/bin /opt/pagella/config /opt/pagella/resources \
             /opt/pagella/var/media /opt/pagella/var/cache /opt/pagella/var/backups /opt/pagella/var/static \
             /etc/nginx/templates /var/www/certbot \
 && chown -R pagella:pagella /opt/pagella \
 && mkdir -p /var/cache/nginx/client_temp /var/cache/nginx/proxy_temp /var/cache/nginx/fastcgi_temp \
             /var/cache/nginx/uwsgi_temp /var/cache/nginx/scgi_temp \
 && chown -R nginx:nginx /var/cache/nginx

COPY --from=modules /build/ngx_http_brotli_filter_module.so /etc/nginx/modules/
COPY --from=modules /build/ngx_http_brotli_static_module.so /etc/nginx/modules/

# 主配置与两份 server 模板内置进镜像；运行时由入口脚本按 NGINX_CONF 选一份渲染到
# /etc/nginx/conf.d/default.conf（替代官方入口的 envsubst 模板机制）
COPY deploy/nginx/nginx-main.conf /etc/nginx/nginx.conf
COPY deploy/nginx/nginx.conf.tmpl deploy/nginx/nginx-https.conf.tmpl /etc/nginx/templates/

# 构建期断言：nginx 版本、--with-compat、http_v3、brotli 模块可加载、主配置 + HTTP 模板渲染能过 nginx -t
RUN set -eux; \
    nginx -v 2>&1 | tee /tmp/nginx-v.txt; \
    grep -q "nginx/${NGINX_VERSION}" /tmp/nginx-v.txt; \
    nginx -V 2>&1 | tee /tmp/nginx-V.txt; \
    grep -q -- '--with-compat' /tmp/nginx-V.txt; \
    grep -q -- '--with-http_v3_module' /tmp/nginx-V.txt; \
    printf 'load_module modules/ngx_http_brotli_filter_module.so;\nload_module modules/ngx_http_brotli_static_module.so;\nevents {}\nhttp {}\n' > /tmp/load-test.conf; \
    nginx -t -c /tmp/load-test.conf; \
    DOMAIN=example.com HTTP_PORT=80 HTTPS_PORT=443 HTTPS_PORT_SUFFIX= envsubst '${DOMAIN} ${HTTP_PORT} ${HTTPS_PORT} ${HTTPS_PORT_SUFFIX}' < /etc/nginx/templates/nginx.conf.tmpl > /etc/nginx/conf.d/default.conf; \
    nginx -t; \
    rm -f /tmp/load-test.conf /tmp/nginx-v.txt /tmp/nginx-V.txt /etc/nginx/conf.d/default.conf

COPY --from=builder /build/release/pagella /opt/pagella/bin/pagella
COPY deploy/native/config.example.toml /opt/pagella/config/config.example.toml
COPY deploy/docker/docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh

RUN chmod 0755 /opt/pagella/bin/pagella /usr/local/bin/docker-entrypoint.sh \
 && chmod 0640 /opt/pagella/config/config.example.toml \
 && chown pagella:pagella /opt/pagella/config/config.example.toml

ENV PAGELLA_CONFIG=/opt/pagella/config/config.toml \
    PATH=/opt/pagella/bin:$PATH \
    NGINX_CONF=nginx.conf.tmpl

WORKDIR /opt/pagella
EXPOSE 80 443 443/udp
# 官方 nginx 镜像默认 STOPSIGNAL=SIGQUIT；本镜像入口脚本按 SIGTERM 优雅停止 nginx + pagella，必须改回 SIGTERM
STOPSIGNAL SIGTERM

# 入口脚本以 root 启动（nginx master 需要绑 80/443），Pagella 子进程降权到 uid 1000 运行
HEALTHCHECK --interval=15s --timeout=3s --start-period=15s --retries=3 \
  CMD ["pagella", "health"]

ENTRYPOINT ["/usr/local/bin/docker-entrypoint.sh"]
CMD ["serve"]
