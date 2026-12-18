#!/usr/bin/env bash
# Pagella 裸机安装脚本（版本 0.6.11，规格见设计方案 v11 第 23.4 节）
# 适用：解压发布包后在包根目录执行 `sudo bash install.sh`
# 行为（幂等：重复执行不覆盖已存在的配置与数据）：
#   1) 创建 pagella 系统用户/组
#   2) 建 /opt/pagella/{bin,share}、/var/lib/pagella/{media,cache,backup,static}、/etc/pagella
#   3) 复制二进制、share、systemd unit、示例配置、Nginx 示例配置
#   4) chown 给 pagella
#   5) systemctl daemon-reload；已有 config.toml 则 enable --now，否则提示先执行 `pagella install`
#   6) 打印 Nginx 配置放置位置与下一步

set -euo pipefail

PREFIX="/opt/pagella"
DATA_DIR="/var/lib/pagella"
CONF_DIR="/etc/pagella"
UNIT_PATH="/etc/systemd/system/pagella.service"
SERVICE_USER="pagella"

SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

log()  { printf '[install] %s\n' "$*"; }
warn() { printf '[install][WARN] %s\n' "$*" >&2; }
err()  { printf '[install][ERROR] %s\n' "$*" >&2; }

if [ "$(id -u)" -ne 0 ]; then
    err "请以 root 运行：sudo bash install.sh"
    exit 1
fi

if [ ! -f "${SRC_DIR}/bin/pagella" ]; then
    err "未找到 ${SRC_DIR}/bin/pagella —— 请在解压后的发布包根目录执行本脚本"
    exit 1
fi
if [ "$(uname -m)" != "x86_64" ]; then
    warn "本二进制为 x86_64 构建，当前架构 $(uname -m)，可能无法运行"
fi

# 1) 系统用户/组
if ! getent group "$SERVICE_USER" >/dev/null 2>&1; then
    groupadd --system "$SERVICE_USER"
    log "已创建组 ${SERVICE_USER}"
fi
if ! id -u "$SERVICE_USER" >/dev/null 2>&1; then
    useradd --system --gid "$SERVICE_USER" --home-dir "$DATA_DIR" --shell /usr/sbin/nologin "$SERVICE_USER"
    log "已创建系统用户 ${SERVICE_USER}"
fi

# 2) 目录
install -d -m 0755 "$PREFIX" "$PREFIX/bin" "$PREFIX/share"
install -d -m 0750 -o "$SERVICE_USER" -g "$SERVICE_USER" "$DATA_DIR" \
    "$DATA_DIR/media" "$DATA_DIR/cache" "$DATA_DIR/backup" "$DATA_DIR/static"
install -d -m 0750 -o "$SERVICE_USER" -g "$SERVICE_USER" "$CONF_DIR"

# 3) 复制文件
install -m 0755 "${SRC_DIR}/bin/pagella" "${PREFIX}/bin/pagella"
rm -rf "${PREFIX}/share.new"
cp -R "${SRC_DIR}/share" "${PREFIX}/share.new"
rm -rf "${PREFIX}/share.old"
if [ -d "${PREFIX}/share" ]; then
    mv "${PREFIX}/share" "${PREFIX}/share.old"
fi
mv "${PREFIX}/share.new" "${PREFIX}/share"
rm -rf "${PREFIX}/share.old"
if [ -f "${SRC_DIR}/etc/config.example.toml" ]; then
    install -m 0640 "${SRC_DIR}/etc/config.example.toml" "${CONF_DIR}/config.example.toml"
fi
if [ -f "${SRC_DIR}/etc/pagella.service" ]; then
    install -m 0644 "${SRC_DIR}/etc/pagella.service" "$UNIT_PATH"
fi
if [ -d /etc/nginx/conf.d ] && [ ! -f /etc/nginx/conf.d/pagella.conf ] && [ -f "${SRC_DIR}/etc/nginx.conf.example" ]; then
    install -m 0644 "${SRC_DIR}/etc/nginx.conf.example" /etc/nginx/conf.d/pagella.conf
    NGINX_PLACED=1
else
    NGINX_PLACED=0
fi
if [ -d "${SRC_DIR}/migrations" ] && ! cmp -s "${SRC_DIR}/migrations/0001_init.sql" "${PREFIX}/share/migrations/0001_init.sql" 2>/dev/null; then
    install -d -m 0755 "${PREFIX}/share/migrations"
    cp -R "${SRC_DIR}/migrations/." "${PREFIX}/share/migrations/"
fi

# 4) 属主
chown -R root:root "$PREFIX/bin"
chown -R root:root "$PREFIX/share"
chmod -R a+rX "$PREFIX/share"
chown -R "${SERVICE_USER}:${SERVICE_USER}" "$DATA_DIR" "$CONF_DIR"

# 4.1) 收敛既有数据文件权限（升级后旧文件不会自动改变）：
#      目录 0750、文件 0640 —— 属主 pagella 读写，属组（Nginx 运行用户）只读，其他用户不可读。
#      数据库含会话与密码哈希，不能 world-readable；静态页/媒体需要 Nginx 读，所以保留组读。
find "$DATA_DIR" -type d -exec chmod 0750 {} + 2>/dev/null || true
find "$DATA_DIR" -type f -exec chmod 0640 {} + 2>/dev/null || true
[ -f "$DATA_DIR/blog.db" ] && chmod 0640 "$DATA_DIR/blog.db"

# 4.2) 反代运行用户必须能读 static/ 与 media/：数据目录是 0750 pagella:pagella，
#      把 Nginx 运行用户（通常 www-data）加入 pagella 组即可（只加组，不改数据属主）。
#      若本机尚未安装 Nginx，则跳过；安装 Nginx 后按 etc/nginx.conf.example 顶部提示手工执行一次。
if command -v nginx >/dev/null 2>&1; then
    # 优先取编译期 --user=（worker 身份）；master 进程是 root，不能用 ps 的第一个结果
    NGINX_USER="$(nginx -V 2>&1 | sed -n 's/.*--user=\([^ ]*\).*/\1/p')"
    if [ -z "$NGINX_USER" ]; then
        NGINX_USER="$(ps -o user= -C nginx 2>/dev/null | tr -d ' ' | grep -v '^root$' | head -1)"
    fi
    if [ -n "$NGINX_USER" ] && [ "$NGINX_USER" != "root" ] && id -u "$NGINX_USER" >/dev/null 2>&1; then
        if ! id -nG "$NGINX_USER" 2>/dev/null | tr ' ' '\n' | grep -qx "$SERVICE_USER"; then
            usermod -aG "$SERVICE_USER" "$NGINX_USER" \
                && log "已把 Nginx 运行用户 ${NGINX_USER} 加入 ${SERVICE_USER} 组（读取 static/ 与 media/；需重启 nginx 生效）"
        fi
    fi
fi

# 运行依赖检查（规格 23.1：缺失时打印安装命令）
if ! (ldconfig -p 2>/dev/null | grep -q 'libvips\.so'); then
    warn "未检测到 libvips42。0.6.11 的媒体转码由内置 image 库完成，不链接 libvips；如需与规格/后续版本保持一致，可执行："
    warn "    sudo apt-get install -y libvips42"
fi

# 5) systemd
if command -v systemctl >/dev/null 2>&1; then
    systemctl daemon-reload || true
    if [ -f "${CONF_DIR}/config.toml" ]; then
        systemctl enable --now pagella || warn "systemctl enable --now pagella 失败，请检查：journalctl -u pagella -n 50"
        log "已启用并启动 systemd 服务 pagella"
    else
        log "已安装 systemd unit（${UNIT_PATH}），尚未初始化配置，服务未启动"
    fi
else
    warn "系统没有 systemctl，跳过 systemd 安装；可手动运行：/opt/pagella/bin/pagella serve"
fi

# 6) 收尾提示
cat <<EOF

[install] 安装完成（Pagella 0.6.11）
--------------------------------------------------------------------
下一步：
  1) 初始化（交互式，询问站点名/管理员/时区，并生成 secret_key）：
       sudo /opt/pagella/bin/pagella install
  2) 启动：
       sudo systemctl enable --now pagella
  3) 配置 Nginx（按需修改 server_name 与证书配置）：
EOF
if [ "$NGINX_PLACED" -eq 1 ]; then
    cat <<EOF
       已放置到 /etc/nginx/conf.d/pagella.conf（来自包内 etc/nginx.conf.example）
EOF
else
    cat <<EOF
       请把包内 etc/nginx.conf.example 复制到 /etc/nginx/conf.d/pagella.conf 并修改 server_name
       （如已有同名文件则未覆盖，请手工核对）
EOF
fi
cat <<EOF
       sudo nginx -t && sudo systemctl reload nginx
  4) 验证：
       curl -fsS http://127.0.0.1:8787/healthz
       sudo -u pagella /opt/pagella/bin/pagella health
--------------------------------------------------------------------
配置文件：${CONF_DIR}/config.toml（由 pagella install 生成，0640）
数据目录：${DATA_DIR}（数据库、媒体、静态页、缓存、备份）
卸载：    sudo bash ${SRC_DIR}/uninstall.sh   （默认保留数据；加 --purge 一并删除）
EOF
