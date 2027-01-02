use super::*;

#[derive(Parser, Debug)]
#[command(name = "pagella", version, about = "Pagella —— 单机极致性能动态博客")]
pub(crate) struct Cli {
    /// 配置文件路径（默认取 PAGELLA_CONFIG，其次 /opt/pagella/config/config.toml，再退到 ./config.toml）
    #[arg(long, global = true, env = "PAGELLA_CONFIG")]
    pub(crate) config: Option<PathBuf>,
    #[command(subcommand)]
    pub(crate) cmd: Cmd,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Cmd {
    /// 初始化：写配置、建库、创建管理员
    Install(InstallArgs),
    /// 幂等迁移数据库
    Migrate,
    /// 启动 HTTP 服务
    Serve {
        /// 额外监听地址（覆盖 config.server.bind）
        #[arg(long)]
        bind: Option<String>,
        /// A5：监听 usr/ 主题模板与资源变化，按依赖局部重建静态页并刷新主题
        #[arg(long)]
        watch: bool,
    },
    /// 查看生效配置（脱敏，标注来源：default / file / env）
    Config {
        #[command(subcommand)]
        op: ConfigCmd,
    },
    /// 检查已发布正文与站内链接（404 / 301 报表）
    CheckLinks {
        /// 以 JSON 输出
        #[arg(long)]
        json: bool,
    },
    /// 文章管理
    Post {
        #[command(subcommand)]
        op: PostCmd,
    },
    /// 立即备份数据库（VACUUM INTO）；可用 --keep N 自动清理旧备份
    Backup {
        /// 只保留最近 N 份 `blog-*.db` 备份（不填或 0 = 不清理；pre-migrate / pre-restore 等手工留底不动）
        #[arg(long)]
        keep: Option<usize>,
    },
    /// 缓存相关操作
    Cache {
        #[command(subcommand)]
        op: CacheCmd,
    },
    /// 派生图片缓存管理（清理未被静态页引用的孤儿派生图）
    Derived {
        #[command(subcommand)]
        op: DerivedCmd,
    },
    /// 生成压测数据集（文章 + 评论）
    Seed(SeedArgs),
    /// 用户管理
    User {
        #[command(subcommand)]
        op: UserCmd,
    },
    /// 主题管理
    Theme {
        #[command(subcommand)]
        op: ThemeCmd,
    },
    /// 插件管理
    Plugin {
        #[command(subcommand)]
        op: PluginCmd,
    },
    /// 应用令牌管理（JSON API 认证）
    Token {
        #[command(subcommand)]
        op: TokenCmd,
    },
    /// 导入外部内容（自动识别 Pagella JSON / WordPress WXR / Typecho .dat / Markdown）
    Import(ImportArgs),
    /// 探活（请求本机 /healthz，退出码 0 表示健康）
    Health,
    /// 打印版本信息
    Version,
}

#[derive(Parser, Debug)]
pub(crate) struct SeedArgs {
    /// 生成文章数
    #[arg(long, default_value_t = 1000)]
    pub(crate) posts: usize,
    /// 生成评论数
    #[arg(long, default_value_t = 50000)]
    pub(crate) comments: usize,
    /// 作者登录名（默认取第一位 admin）
    #[arg(long)]
    pub(crate) author: Option<String>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum UserCmd {
    /// 新建用户
    Add {
        #[arg(long)]
        name: String,
        #[arg(long)]
        mail: String,
        #[arg(long)]
        pass: String,
        #[arg(long, default_value = "editor")]
        role: String,
        #[arg(long, default_value = "Asia/Shanghai")]
        timezone: String,
    },
    /// 重置密码
    Passwd {
        #[arg(long)]
        name: String,
        #[arg(long)]
        pass: String,
    },
    /// 列出全部用户
    List,
}

#[derive(Subcommand, Debug)]
pub(crate) enum ThemeCmd {
    /// 列出已发现的主题
    List,
    /// 校验主题能否激活
    Check { slug: String },
    /// 激活主题（并递增 content_epoch）
    Activate { slug: String },
    /// 新建主题骨架（复制默认主题并改名，可直接激活后修改）
    New { slug: String },
}

#[derive(Subcommand, Debug)]
pub(crate) enum PluginCmd {
    /// 列出插件（内置与已安装；* 表示已启用）
    List,
    /// 从 zip 包安装插件（与后台「上传插件」等价；安装后默认不启用）
    Install {
        /// 插件 zip 路径（根目录或唯一子目录内含 plugin.toml）
        zip: String,
    },
    /// 删除已安装的用户插件（内置插件不可删除）
    #[command(alias = "uninstall")]
    Remove {
        /// 插件 id
        id: String,
    },
    /// 启用插件（重启服务后生效）
    Enable { id: String },
    /// 停用插件（重启服务后生效）
    Disable { id: String },
}

#[derive(Subcommand, Debug)]
pub(crate) enum TokenCmd {
    /// 创建令牌（明文只显示一次）
    Create {
        /// 所属用户登录名
        #[arg(long)]
        user: String,
        /// 令牌名称（便于识别用途）
        #[arg(long, default_value = "默认令牌")]
        name: String,
        /// 有效期天数（不传或 0 表示永不过期）
        #[arg(long)]
        days: Option<i64>,
    },
    /// 列出令牌（不显示明文）
    List {
        /// 只看某个用户的令牌（不传则列出全部用户）
        #[arg(long)]
        user: Option<String>,
    },
    /// 撤销令牌
    Revoke { id: i64 },
}

#[derive(Parser, Debug)]
pub(crate) struct ImportArgs {
    /// 要导入的文件或目录（.json / WXR .xml / Typecho .dat / 带 front-matter 的 Markdown 或目录）
    pub(crate) path: PathBuf,
    /// 只演练不写库（统计将导入/跳过的数量）
    #[arg(long)]
    pub(crate) dry_run: bool,
    /// 把导入内容归属到哪个登录名（默认第一位 admin）
    #[arg(long)]
    pub(crate) author: Option<String>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum CacheCmd {
    /// 清空内存缓存并递增 content_epoch
    Flush,
    /// 全站级重建静态页（Tier 0）+ 预热；--stats 输出 C3 构建清单与指标
    Rebuild {
        #[arg(long)]
        stats: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum DerivedCmd {
    /// 清理未被当前静态页引用的派生图缓存（Hugo --gc 思路；派生图可按需重生，不影响原图/数据库）
    Gc {
        /// 只统计不删除
        #[arg(long)]
        dry_run: bool,
        /// 未被引用但最近 N 天内修改过的文件也保留（默认 0 = 全部可删）
        #[arg(long, default_value_t = 0)]
        keep_days: u64,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum ConfigCmd {
    /// 展示脱敏后的生效配置（--json 机器可读）
    Show {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum PostCmd {
    /// 列出内容（可按状态/类型过滤）
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        r#type: Option<String>,
    },
}

#[derive(Parser, Debug)]
pub(crate) struct InstallArgs {
    #[arg(long)]
    pub(crate) site_name: Option<String>,
    #[arg(long)]
    pub(crate) site_url: Option<String>,
    #[arg(long)]
    pub(crate) admin_user: Option<String>,
    #[arg(long)]
    pub(crate) admin_mail: Option<String>,
    #[arg(long)]
    pub(crate) admin_pass: Option<String>,
    #[arg(long)]
    pub(crate) timezone: Option<String>,
    /// 站点描述（用于分享卡片与 RSS；可留空，之后可在后台「设置」修改）
    #[arg(long)]
    pub(crate) site_description: Option<String>,
    /// 数据目录（默认 /opt/pagella/var）；给出时据此推导 database/static/media 路径（资源目录取上一级的 usr/）
    #[arg(long)]
    pub(crate) data_dir: Option<PathBuf>,
    /// 非交互模式（缺参数直接报错而不是提示）
    #[arg(long)]
    pub(crate) non_interactive: bool,
}
