# 升级指南（UPGRADE）

Pagella 的版本号遵循语义化版本：`MAJOR.MINOR.PATCH`。数据库结构版本记在 `schema`（SQLite `user_version` 与 `options.db_schema` 镜像），代码声明自己支持的 schema。

| 升级类型 | 示例 | 数据库迁移 | 操作 |
| --- | --- | --- | --- |
| PATCH | 0.1.3 → 0.1.4 | 通常无结构变化，启动时自动校验；0.1.4 新增 schema v2（`contents.title_raw`，自动回填） | 替换二进制重启 |
| MINOR | 0.1.x → 0.2.0 | 自动执行 `migrations/` 中新增脚本 | 先自动备份，再重启 |
| MAJOR | 0.x → 1.0 | 可能有不兼容变更 | 阅读本文件对应章节，按手工步骤执行 |

## 通用原则

1. **先备份再升级**：
   - 容器：`docker compose exec -T app pagella backup`
   - 裸机：`pagella backup`
   - 备份文件为 `VACUUM INTO` 生成的独立 SQLite 文件，可直接作为回滚数据。
2. **迁移前自动留副本**：`pagella migrate` 在已有数据库上执行前会把 `blog.db` 复制为同目录 `blog.db.bak`（每次覆盖上一个 `.bak`）。`pagella serve` 首启时也会先执行同样的迁移流程。
3. **迁移幂等**：重复执行 `migrate` 不会重复建表或改表。
4. **降级拒启**：当数据库的 `db_schema` 高于当前二进制支持的 schema 时，`serve` 与 `migrate` 都会拒绝启动并提示：
   `数据库由更新版本创建（db_schema=N > 代码支持 M），拒绝启动；请使用更新版本的 pagella`。
   此时要么换回新版二进制，要么从升级前的备份恢复数据库。
5. **配置向后兼容**：`config.toml` 新增字段带默认值；未知字段只警告不报错。少量必须的新字段（例如 `security.secret_key`）在缺失时拒绝启动，`pagella install` 会补齐。

## PATCH 升级（例如 0.1.3 → 0.1.4）

1. 备份：`pagella backup`（容器内同）。
2. 替换二进制 / 拉取新镜像：
   - 容器：把 `.env` 或 `docker-compose.yml` 里的镜像标签改为新版本，`docker compose pull app web`（或 `caddy`），`docker compose up -d app web`。
   - 裸机：解包新包，`sudo bash install.sh`（会原子替换 `/opt/pagella/share` 与二进制，保留 `/etc/pagella` 与 `/var/lib/pagella`），`sudo systemctl restart pagella`。
3. 验证：`curl -fsS http://127.0.0.1:8787/healthz`，确认 `version` 为新版本、`status=ok`。
4. 回滚：换回旧二进制重启；若数据结构有变化，用升级前备份覆盖 `blog.db`（先停服务）。

## MINOR 升级（例如 0.1.x → 0.2.0）

1. 停写或低峰期操作，先备份。
2. 如有新增迁移脚本，`migrations/` 会随包/镜像更新；`serve` 启动会自动迁移。
   想先单独跑迁移：`pagella migrate`（会自动生成 `blog.db.bak`）。
3. 重启应用并核对 `/healthz` 的 `schema` 与 `version`。
4. 若新版本引入新的必填配置项，`install --non-interactive` 的输出会提示；按 `config.example.toml` 中带中文注释的字段补齐。
5. 静态页（Tier 0）：升级后首次请求会按新模板重建 `static/`；如需全量清理，停服务后删除 `static/` 下内容再启动。

## MAJOR 升级（例如 0.x → 1.0）

MAJOR 版本可能包含不兼容变更（配置项改名、模板变量变更、默认主题结构调整等）。每个 MAJOR 版本的发布说明会在本文件追加「从 X 升到 Y」章节，列出：不兼容项清单、手工迁移命令、回滚步骤。**没有对应章节前不要直接升级 MAJOR 版本。**

## 回滚步骤

1. 停止 `app`（`docker compose stop app` / `sudo systemctl stop pagella`）。
2. 恢复数据库：用升级前的备份文件覆盖 `config.database.path` 指向的 `blog.db`，并删除同目录 `blog.db-wal` 与 `blog.db-shm`。
3. 换回旧版本二进制/镜像并启动。
4. `curl -fsS http://127.0.0.1:8787/healthz` 确认 `status=ok`、`schema` 与旧版本一致。
5. 若旧版本不支持新版本写的静态页，可删除 `cache.static_dir` 下全部文件让应用重建。

## 升级后的自检清单

- [ ] `/healthz` 返回 200，`status=ok`，`db=ok`，`version` 为新版本
- [ ] 首页、任一篇已发布文章、归档、RSS（`/feed.xml`）可正常打开
- [ ] 后台可登录，仪表盘无报错
- [ ] 主题与已启用插件在 `pagella theme list` / `pagella plugin list` 中状态正常
- [ ] `static/index.html` 与 `static/index.html.br` 存在且时间戳已更新
- [ ] Nginx 响应头断言：`x-content-type-options: nosniff`、`content-security-policy`、HTTPS 下 `strict-transport-security`
