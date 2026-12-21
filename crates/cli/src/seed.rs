use super::*;

/// 简易 xorshift64* 伪随机数（seed 命令用，避免额外依赖）。
pub(crate) struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed | 1)
    }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

pub(crate) fn seed_markdown(rng: &mut Rng, idx: usize, with_code: bool) -> String {
    const OPEN: [&str; 6] = [
        "写这篇记录的时候，窗外正下着细雨。",
        "这是一篇用于压测与验收的种子文章，编号 {i}。",
        "很多时候，一个系统真正的瓶颈并不在代码里，而在数据量与访问模式的组合里。",
        "把复杂的事情拆开来看，往往只剩下几件朴素的小事。",
        "今天的主题依然围绕慢查询、缓存与一致性的取舍展开。",
        "整理了一些近期实践中的零散想法，留作备忘。",
    ];
    const BODY: [&str; 8] = [
        "第一件要确认的事，是把「读路径」与「写路径」彻底分开：读路径只做拼接与清洗，写路径才做渲染与落盘。",
        "缓存的失效策略比缓存本身更重要，键里带上内容纪元，就能把「全量清空」变成「自然过期」。",
        "数据库连接参数往往被忽略，WAL、busy_timeout 与 mmap_size 的组合，直接决定了并发下的延迟分布。",
        "模板渲染是最容易被低估的部分，把模板编译成字节码缓存起来，单次渲染的开销可以压到几百微秒。",
        "静态页落盘之后，源站几乎不用再参与首页请求，只有带会话或查询串的访问才会回源。",
        "任何一次性能优化，都应该先有可复现的基准数据，再去动代码，否则很容易优化了错误的方向。",
        "安全与性能并不矛盾：参数化查询、输出转义、限流与预压缩，都是可以同时做好的事情。",
        "把默认值设对，比提供一堆开关更有价值；好的默认值本身就是最好的文档。",
    ];
    let mut out = String::new();
    let n_para = 3 + rng.below(3);
    for p in 0..n_para {
        let open = OPEN[rng.below(OPEN.len())].replace("{i}", &idx.to_string());
        out.push_str(&open);
        let n_sent = 2 + rng.below(3);
        for _ in 0..n_sent {
            out.push_str(BODY[rng.below(BODY.len())]);
        }
        if p == 1 {
            out.push_str("\n\n## 一点补充\n\n");
            out.push_str("- 先测量，再优化；\n- 先正确，再快速；\n- 先默认，再可选。\n\n");
        } else {
            out.push_str("\n\n");
        }
    }
    if with_code {
        out.push_str("```rust\nfn main() {\n    let url = \"sqlite://blog.db\";\n    println!(\"hello pagella: {url}\");\n}\n```\n\n");
    }
    out.push_str("> 以上内容由 `pagella seed` 生成，仅用于基准测试。\n");
    out
}

pub(crate) async fn cmd_seed(cfg: &Config, args: SeedArgs) -> Result<()> {
    let db = Db::connect(Path::new(&cfg.database.path), cfg.database.busy_timeout_ms).await?;
    let _ = db.migrate().await?;
    repo::opt_ensure_defaults(&db).await?;
    let users = repo::user_list(&db).await?;
    let author = match &args.author {
        Some(name) => users
            .iter()
            .find(|u| u.name == *name)
            .cloned()
            .with_context(|| format!("找不到用户：{name}"))?,
        None => users
            .iter()
            .find(|u| u.role == "admin")
            .or_else(|| users.first())
            .cloned()
            .context("数据库里还没有任何用户，请先执行 `pagella install`")?,
    };
    let seed0 = (now() as u64) ^ (args.posts as u64).rotate_left(17) ^ (args.comments as u64).rotate_left(31);
    let mut rng = Rng::new(seed0);
    const TAGS: [&str; 12] = ["Rust", "SQLite", "性能", "缓存", "Nginx", "Docker", "随笔", "记录", "Web", "安全", "模板", "工具"];
    let base = now() - (args.posts as i64) * 7200;
    let mut post_ids: Vec<(i64, i64)> = Vec::with_capacity(args.posts);
    let mut used_tags: Vec<i64> = Vec::new();
    let t0 = std::time::Instant::now();
    for i in 1..=args.posts {
        let title = format!("种子文章 {i:04}：{}, 与一点实践", TAGS[rng.below(TAGS.len())]);
        let text = seed_markdown(&mut rng, i, i % 3 == 0);
        let rendered = pagella_render::render_markdown(&text);
        let excerpt = pagella_render::excerpt_from_html(&rendered.html, 150);
        let hh = pagella_render::html_hash(&text, &[]);
        let created = base + (i as i64) * 7200 + (rng.below(3600) as i64);
        let input = repo::ContentInput {
            lang: String::new(),
            translation_key: String::new(),
            title: title.clone(),
            title_raw: title.clone(),
            slug: format!("seed-{i:04}"),
            r#type: "post".to_string(),
            status: "publish".to_string(),
            author_id: author.id,
            created_at: created,
            modified_at: created,
            text,
            html: rendered.html,
            html_hash: hh,
            excerpt,
            allow_comment: 1,
            password: String::new(),
            template: String::new(),
            sort_order: 0,
            cover_media_id: None,
            url_path: String::new(),
        };
        let cid = repo::content_create(&db, &input).await?;
        let n_tags = 1 + rng.below(4);
        let mut ids: Vec<i64> = Vec::with_capacity(n_tags);
        for _ in 0..n_tags {
            let t = TAGS[rng.below(TAGS.len())];
            let mid = repo::meta_find_or_create(&db, "tag", t).await?;
            if !ids.contains(&mid) {
                ids.push(mid);
            }
            used_tags.push(mid);
        }
        repo::set_rels(&db, cid, &ids).await?;
        post_ids.push((cid, created));
    }
    for mid in used_tags {
        let _ = repo::meta_recount(&db, mid).await;
    }
    println!("✓ 已生成文章 {} 篇（{:.1}s）", post_ids.len(), t0.elapsed().as_secs_f64());

    const C_TEXT: [&str; 8] = [
        "写得很清楚，收藏了。",
        "刚好最近也在看这部分，受益匪浅。",
        "这个思路很赞，回头试一下。",
        "有个小问题想请教：并发下的表现如何？",
        "排版舒服，读起来不累。",
        "赞同「先测量再优化」这句。",
        "期待后续的实践记录。",
        "学到了，感谢分享。",
    ];
    let mut touched: Vec<i64> = Vec::new();
    if !post_ids.is_empty() {
        for j in 1..=args.comments {
            let (cid, created) = post_ids[rng.below(post_ids.len())];
            let created_at = created + 60 + (rng.below(86400 * 30) as i64);
            let created_at = created_at.min(now());
            let ci = repo::CommentInput {
                cid,
                parent_id: 0,
                author_id: 0,
                author: format!("读者{}", rng.below(9000) + 1000),
                mail: format!("reader{}@example.com", j),
                url: String::new(),
                ip_prefix: format!("10.{}.{}", rng.below(256), rng.below(256)),
                agent: "pagella-seed".to_string(),
                text: C_TEXT[rng.below(C_TEXT.len())].to_string(),
                status: if rng.below(100) < 95 { "approved".to_string() } else { "waiting".to_string() },
            };
            let id = repo::comment_insert_at(&db, &ci, created_at).await?;
            let _ = id;
            if !touched.contains(&cid) {
                touched.push(cid);
            }
        }
        for cid in touched {
            let _ = repo::recompute_comments_num(&db, cid).await;
        }
        println!("✓ 已生成评论 {} 条（{:.1}s）", args.comments, t0.elapsed().as_secs_f64());
    }
    println!("完成。下一步：`pagella cache rebuild` 预热静态页与缓存。");
    Ok(())
}
