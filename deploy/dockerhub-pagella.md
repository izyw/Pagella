# Pagella

Pagella 是一个开源的博客引擎：一个 Rust 程序 + 一个 SQLite 数据库，单机就能跑起完整的博客站点，前后台、评论、搜索、RSS 都在里面。

- 源码与完整文档：<https://github.com/izyw/pagella>
- 更新记录：<https://github.com/izyw/pagella/blob/main/CHANGELOG.md>
- 配套反代镜像：`izyw/pagella-web`（Nginx，负责 HTTPS、压缩与静态页直出）

## 这个镜像里有什么

- `/usr/local/bin/pagella`：前台、后台、命令行三合一的应用二进制
- `/opt/pagella/share/`：默认主题「纸墨」、后台资源、3 个内置插件（`read-count`、`comment-notify`、`code-copy`）
- 默认配置目录 `/etc/pagella`，数据目录 `/var/lib/pagella`（`blog.db`、`static/`、`media/`、`backup/`）
- 应用默认只监听 `127.0.0.1:8787`，不直接对外；对外由反向代理或 `pagella-web` 负责

## 一分钟试跑

不带反向代理和 HTTPS，先看看效果：

```bash
docker run -d --name pagella --restart unless-stopped --network host \
  -v pagella_data:/var/lib/pagella -v pagella_config:/etc/pagella \
  -e PAGELLA_INIT=1 \
  -e PAGELLA__SERVER__PUBLIC_URL=http://127.0.0.1:8787 \
  -e PAGELLA_INIT_ADMIN_PASS='改成你自己的强密码（至少 12 位）' \
  izyw/pagella:0.6.3
```

第一次启动会自动建库、建管理员（用户名 `admin`）。浏览器打开 <http://127.0.0.1:8787>，后台在 `/admin`。

`PAGELLA_INIT=1` 只在 `/etc/pagella/config.toml` 还不存在时生效；没有它，首次启动会提示未初始化并退出，不会悄悄用默认配置跑起来。

## 正式部署（推荐）

生产环境用发布包里的 Compose 编排：`izyw/pagella` + `izyw/pagella-web`（有域名时再加 `certbot` 申请 Let's Encrypt 证书）。一条命令在线装好（Docker、域名、证书、每日备份全部配好）：

```bash
curl -fsSL https://raw.githubusercontent.com/izyw/pagella/main/deploy/get.sh | sudo bash
```

脚本会逐项询问域名、证书邮箱、站点名、管理员账号密码与时区。机器上已有 Docker 的，加 `--skip-docker-install`。

手动用 Compose 部署的步骤（`.env` 怎么写、怎么开 HTTPS）见源码仓库 README 的「使用说明书 → 安装」一节：<https://github.com/izyw/pagella#安装>

## 环境变量

| 变量 | 作用 |
| --- | --- |
| `PAGELLA_INIT=1` | 首次启动时自动初始化（生成配置、建库、建管理员） |
| `PAGELLA_INIT_ADMIN_PASS` | 初始管理员密码，至少 12 位，必须替换示例值 |
| `PAGELLA_INIT_ADMIN_USER` / `PAGELLA_INIT_ADMIN_MAIL` / `PAGELLA_INIT_SITE_NAME` / `PAGELLA_INIT_TIMEZONE` | 初始管理员用户名、邮箱、站点名、时区 |
| `PAGELLA__SERVER__PUBLIC_URL` | 对外访问地址（如 `https://blog.example.com`） |
| `PAGELLA__<SECTION>__<KEY>` | 覆盖 `config.toml` 里任意一项，如 `PAGELLA__SERVER__TRUST_PROXY=true` |

优先级：环境变量 > 配置文件 > 默认值。

## 数据卷

| 挂载点 | 内容 |
| --- | --- |
| `/var/lib/pagella` | `blog.db`、静态页 `static/`、图片 `media/`、备份 `backup/` |
| `/etc/pagella` | `config.toml` |

备份用 `docker compose exec -T app pagella backup`（或 `docker run --rm -v pagella_data:/var/lib/pagella -v pagella_config:/etc/pagella izyw/pagella:0.6.3 pagella backup`），只备 `blog.db`，生成一致性副本到 `/var/lib/pagella/backup/`。

## 标签

仓库只推送带版本号的标签，当前为 `0.6.3`（另有 `0.6.1`、`0.6.2` 两个旧版本），不提供 `latest`，请固定版本号使用。升级步骤与回滚见 <https://github.com/izyw/pagella/blob/main/UPGRADE.md>。

## 定位与限制

- 面向个人自托管的单机单站博客，不做多站点、多租户与对象存储
- 图片处理暂不支持 AVIF
- 第三方插件以外部进程运行，没有沙箱，只装可信来源的插件
- 数据库文件不加密，数据保护依赖磁盘或数据卷加密

## 许可

GNU General Public License v3.0（GPL-3.0-only），全文见 <https://github.com/izyw/pagella/blob/main/LICENSE>。
