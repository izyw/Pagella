use super::*;
use crate::db::Db;
use std::sync::atomic::{AtomicU64, Ordering};

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "pagella-core-{}-{}-{}",
        tag,
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("创建临时目录");
    dir
}

async fn seed_db(tag: &str) -> (std::path::PathBuf, Db) {
    let dir = tmp_dir(tag);
    let db = Db::connect(&dir.join("blog.db"), 5000).await.expect("连接测试库");
    assert_eq!(db.migrate().await.expect("迁移"), crate::version::SCHEMA_VERSION);
    sqlx::query("INSERT INTO users(id, name, slug, mail, password_hash, role, created_at) VALUES(1,'t','t','t@example.com','x','admin',1)")
        .execute(&db.pool)
        .await
        .expect("插入测试用户");
    (dir, db)
}

#[tokio::test]
async fn content_title_raw_roundtrip_and_derived_update() {
    let (dir, db) = seed_db("derived").await;
    let input = ContentInput {
        lang: String::new(),
        translation_key: String::new(),
        title: "过滤后标题".into(),
        title_raw: "原始标题".into(),
        slug: "p1".into(),
        r#type: "post".into(),
        status: "publish".into(),
        author_id: 1,
        created_at: 100,
        modified_at: 200,
        text: "原文".into(),
        html: "<p>旧</p>".into(),
        html_hash: "h1".into(),
        excerpt: "旧摘要".into(),
        allow_comment: 1,
        password: String::new(),
        template: String::new(),
        sort_order: 0,
        cover_media_id: None,
        url_path: String::new(),
    };
    let id = content_create(&db, &input).await.expect("创建内容");
    let c = content_by_id(&db, id).await.expect("读取").expect("存在");
    assert_eq!(c.title, "过滤后标题");
    assert_eq!(c.title_raw, "原始标题");
    assert_eq!(c.modified_at, 200);

    // 写路径重放：只更新派生列（title/html/html_hash/excerpt），不改 modified_at / text / title_raw
    content_update_derived(&db, id, "重放标题", "<p>新</p>", "h2", "新摘要")
        .await
        .expect("重放更新");
    let c = content_by_id(&db, id).await.expect("读取").expect("存在");
    assert_eq!(c.title, "重放标题");
    assert_eq!(c.html, "<p>新</p>");
    assert_eq!(c.html_hash, "h2");
    assert_eq!(c.excerpt, "新摘要");
    assert_eq!(c.title_raw, "原始标题", "title_raw 不应被重放覆盖");
    assert_eq!(c.text, "原文", "text 不应被重放改写");
    assert_eq!(c.modified_at, 200, "重放不应改变文章修改时间");

    let rows = content_all_for_rebuild(&db).await.expect("重放输入");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0].title_raw, "原始标题");

    // 普通保存写入 title_raw
    let upd = ContentUpdate {
        lang: String::new(),
        translation_key: String::new(),
        title: "新标题".into(),
        title_raw: "新原始标题".into(),
        slug: "p1".into(),
        status: "publish".into(),
        text: "新原文".into(),
        html: "<p>再新</p>".into(),
        html_hash: "h3".into(),
        excerpt: "再新摘要".into(),
        allow_comment: 1,
        password: String::new(),
        template: String::new(),
        sort_order: 0,
        cover_media_id: None,
        url_path: "/custom/p1.html".into(),
        created_at: 100,
        modified_at: 300,
    };
    content_update(&db, id, &upd).await.expect("更新内容");
    let c = content_by_id(&db, id).await.expect("读取").expect("存在");
    assert_eq!(c.title, "新标题");
    assert_eq!(c.title_raw, "新原始标题");
    assert_eq!(c.modified_at, 300);
    assert_eq!(c.url_path, "/custom/p1.html", "自定义链接应能落库并读回");
    let links = content_links_all(&db).await.expect("链接行");
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].url_path, "/custom/p1.html");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn comment_insert_with_count_and_views_batch() {
    let (dir, db) = seed_db("speed069").await;
    sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(1,'t','p','post','publish',1,1,1,'x','<p>x</p>','h','e')")
        .execute(&db.pool)
        .await
        .expect("插入内容");
    let mk = |status: &str| CommentInput {
        cid: 1,
        parent_id: 0,
        author_id: 0,
        author: "a".into(),
        mail: "a@b.c".into(),
        url: String::new(),
        ip_prefix: "1.2.3".into(),
        agent: "ua".into(),
        text: "hello".into(),
        status: status.into(),
    };
    let (id1, n1) = comment_insert_with_count(&db, &mk("approved")).await.expect("评论1");
    assert!(id1 > 0);
    assert_eq!(n1, 1, "首条审核通过评论计入 comments_num");
    let (_id2, n2) = comment_insert_with_count(&db, &mk("waiting")).await.expect("评论2");
    assert_eq!(n2, 1, "待审核评论不改变 comments_num");
    let (_id3, n3) = comment_insert_with_count(&db, &mk("approved")).await.expect("评论3");
    assert_eq!(n3, 2);

    // 批量浏览数：同一 id 多条增量累加，不存在的 id 忽略，空批次不报错
    add_views_batch(&db, &[(1, 5), (999, 3), (1, 7), (0, 1)]).await.expect("批量 views");
    let c = content_by_id(&db, 1).await.expect("读取").expect("存在");
    assert_eq!(c.views, 12);
    add_views_batch(&db, &[]).await.expect("空批次");
    let c = content_by_id(&db, 1).await.expect("读取").expect("存在");
    assert_eq!(c.views, 12);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn comments_insert_batch_groups_counts() {
    let (dir, db) = seed_db("speed069b").await;
    sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(1,'t','p1','post','publish',1,1,1,'x','<p>x</p>','h','e')")
        .execute(&db.pool)
        .await
        .expect("插入内容1");
    sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(2,'t2','p2','post','publish',1,1,1,'x','<p>x</p>','h','e')")
        .execute(&db.pool)
        .await
        .expect("插入内容2");
    let mk = |cid: i64, status: &str| CommentInput {
        cid,
        parent_id: 0,
        author_id: 0,
        author: "a".into(),
        mail: "a@b.c".into(),
        url: String::new(),
        ip_prefix: "1.2.3".into(),
        agent: "ua".into(),
        text: "hello".into(),
        status: status.into(),
    };
    assert!(comments_insert_batch(&db, &[]).await.expect("空批次").is_empty());
    let batch = vec![
        mk(1, "approved"),
        mk(1, "approved"),
        mk(1, "waiting"),
        mk(2, "approved"),
        mk(2, "waiting"),
    ];
    let ids = comments_insert_batch(&db, &batch).await.expect("批量写入");
    assert_eq!(ids.len(), 5);
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "id 应按提交顺序递增: {ids:?}");
    let c1 = content_by_id(&db, 1).await.expect("读取1").expect("内容1");
    let c2 = content_by_id(&db, 2).await.expect("读取2").expect("内容2");
    assert_eq!(c1.comments_num, 2, "内容1：两条通过 + 一条待审");
    assert_eq!(c2.comments_num, 1, "内容2：一条通过 + 一条待审");
    let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM comments WHERE status = 'waiting'")
        .fetch_one(&db.pool)
        .await
        .expect("统计待审");
    assert_eq!(waiting, 2);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn comments_insert_batch_multichunk_and_order() {
    let (dir, db) = seed_db("speed069c").await;
    for (id, slug) in [(1, "p1"), (2, "p2")] {
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(?,'t',?,'post','publish',1,1,1,'x','<p>x</p>','h','e')")
            .bind(id)
            .bind(slug)
            .execute(&db.pool)
            .await
            .expect("插入内容");
    }
    let mk = |cid: i64, status: &str, text: &str| CommentInput {
        cid,
        parent_id: 0,
        author_id: 0,
        author: "a".into(),
        mail: "a@b.c".into(),
        url: String::new(),
        ip_prefix: "1.2.3".into(),
        agent: "ua".into(),
        text: text.into(),
        status: status.into(),
    };
    // 跨越 64 行分块边界：130 条，其中偶数下标 approved；内容 1 与 2 交替
    let mut batch = Vec::with_capacity(130);
    for i in 0..130usize {
        let cid = if i % 2 == 0 { 1 } else { 2 };
        let status = if i % 3 != 0 { "approved" } else { "waiting" };
        batch.push(mk(cid, status, &format!("m{i}")));
    }
    let exp1 = batch.iter().filter(|c| c.cid == 1 && c.status == "approved").count() as i64;
    let exp2 = batch.iter().filter(|c| c.cid == 2 && c.status == "approved").count() as i64;
    let ids = comments_insert_batch(&db, &batch).await.expect("批量写入");
    assert_eq!(ids.len(), 130);
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "多块插入返回 id 仍应递增: {:?}", &ids[60..70]);
    let c1 = content_by_id(&db, 1).await.expect("读取1").expect("内容1");
    let c2 = content_by_id(&db, 2).await.expect("读取2").expect("内容2");
    assert_eq!(c1.comments_num, exp1, "内容1 通过条数");
    assert_eq!(c2.comments_num, exp2, "内容2 通过条数");
    // 评论内容与 id 一一对应（第 64 行跨块后不错位）
    for (i, id) in ids.iter().enumerate() {
        let text: String = sqlx::query_scalar("SELECT text FROM comments WHERE id = ?")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .expect("读回评论");
        assert_eq!(text, format!("m{i}"), "第 {i} 条评论内容应与提交顺序一致");
    }
    // 再写一批（跨事务累加）：只增不减
    let more = vec![mk(1, "approved", "again"), mk(1, "waiting", "w2")];
    comments_insert_batch(&db, &more).await.expect("第二批");
    let c1 = content_by_id(&db, 1).await.expect("读取1").expect("内容1");
    assert_eq!(c1.comments_num, exp1 + 1);
    // 计数与重算口径一致（无漂移）
    let drift: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM contents c WHERE c.comments_num <> (SELECT COUNT(*) FROM comments m WHERE m.cid = c.id AND m.status = 'approved')",
    )
    .fetch_one(&db.pool)
    .await
    .expect("一致性校验");
    assert_eq!(drift, 0, "comments_num 应与 approved 计数一致");
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn search_fts_total_across_pages() {
    let (dir, db) = seed_db("search070").await;
    let mut id = 0i64;
    for i in 0..5 {
        id += 1;
        sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(?, ?, ?, 'post', 'publish', 1, 100, 100, ?, '<p>x</p>', 'h', 'e')")
            .bind(id)
            .bind(format!("性能优化第{i}篇"))
            .bind(format!("p{i}"))
            .bind(format!("关于性能优化的正文 {i}"))
            .execute(&db.pool)
            .await
            .expect("插入文章");
    }
    // 草稿与独立页面不计入检索
    sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(90,'性能优化草稿','draft1','post','draft',1,100,100,'性能优化','<p>x</p>','h','e')")
        .execute(&db.pool)
        .await
        .expect("插入草稿");
    sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(91,'性能优化页面','page1','page','publish',1,100,100,'性能优化','<p>x</p>','h','e')")
        .execute(&db.pool)
        .await
        .expect("插入页面");

    let q = "性能优化";
    let (h0, t0) = search(&db, q, 2, 0).await.expect("首页");
    assert_eq!(h0.len(), 2);
    assert_eq!(t0, 5, "总数应为全部命中 5 条，与分页 limit 无关");
    let (h1, t1) = search(&db, q, 2, 2).await.expect("第二页");
    assert_eq!(h1.len(), 2);
    assert_eq!(t1, 5);
    // offset 恰等于总数：空页但总数仍为 5
    let (h2, t2) = search(&db, q, 2, 5).await.expect("末页后一页");
    assert!(h2.is_empty());
    assert_eq!(t2, 5, "越过末页仍需返回精确总数");
    // offset 大于总数
    let (h3, t3) = search(&db, q, 2, 99).await.expect("越界页");
    assert!(h3.is_empty());
    assert_eq!(t3, 5);
    // 无匹配
    let (h4, t4) = search(&db, "完全不存在的检索词", 10, 0).await.expect("无匹配");
    assert!(h4.is_empty());
    assert_eq!(t4, 0);
    // 空查询
    let (h5, t5) = search(&db, "   ", 10, 0).await.expect("空查询");
    assert!(h5.is_empty());
    assert_eq!(t5, 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn migrate_v1_to_v2_backfills_title_raw() {
    let dir = tmp_dir("mig");
    let db = Db::connect(&dir.join("blog.db"), 5000).await.expect("连接测试库");
    // 手工构造 schema v1 库（与 0.1.3 的库一致）
    let mut tx = db.pool.begin().await.expect("开启事务");
    sqlx::raw_sql(include_str!("../../../../migrations/0001_init.sql"))
        .execute(&mut *tx)
        .await
        .expect("执行 v1 初始化");
    tx.commit().await.expect("提交");
    sqlx::query("INSERT INTO options(name, value) VALUES('db_schema','1')")
        .execute(&db.pool)
        .await
        .expect("写入 db_schema=1");
    sqlx::query("INSERT INTO users(id, name, slug, mail, password_hash, role, created_at) VALUES(1,'t','t','t@example.com','x','admin',1)")
        .execute(&db.pool)
        .await
        .expect("插入测试用户");
    sqlx::query("INSERT INTO contents(id, title, slug, type, status, author_id, created_at, modified_at, text, html, html_hash, excerpt) VALUES(1,'旧标题','old','post','publish',1,1,1,'t','<p>x</p>','h','e')")
        .execute(&db.pool)
        .await
        .expect("插入旧内容");

    assert_eq!(db.migrate().await.expect("v1→v4 迁移"), crate::version::SCHEMA_VERSION);
    assert_eq!(db.schema_version().await.expect("schema"), crate::version::SCHEMA_VERSION);
    let c = content_by_id(&db, 1).await.expect("读取").expect("存在");
    assert_eq!(c.title, "旧标题");
    assert_eq!(c.title_raw, "旧标题", "迁移应把旧标题回填为 title_raw");
    assert_eq!(c.text, "t");
    assert_eq!(c.html, "<p>x</p>");
    assert_eq!(c.url_path, "", "旧内容 url_path 应默认空串");
    // v4：api_tokens 表已建好、可查
    let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_tokens").fetch_one(&db.pool).await.expect("api_tokens 可查");
    assert_eq!(n, 0);

    // 幂等：重复迁移不再改动数据
    assert_eq!(db.migrate().await.expect("再次迁移"), crate::version::SCHEMA_VERSION);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn fields_normalize_and_revisions_snapshot() {
    let (dir, db) = seed_db("fieldsrev").await;
    // 归一化：去空白、丢空名、同名后者覆盖、排序
    let norm = normalize_fields(&[
        (" zeta ".into(), " 1 ".into()),
        ("alpha".into(), "a".into()),
        ("".into(), "ignored".into()),
        ("alpha".into(), "b".into()),
    ])
    .expect("normalize");
    assert_eq!(norm, vec![("alpha".to_string(), "b".to_string()), ("zeta".to_string(), "1".to_string())]);
    assert!(normalize_fields(&[("bad name".into(), "v".into())]).is_err());
    assert!(normalize_fields(&[("n".into(), "x".repeat(FIELD_VALUE_MAX_CHARS + 1))]).is_err());

    let input = ContentInput {
        lang: String::new(),
        translation_key: String::new(),
        title: "标题".into(),
        title_raw: "标题".into(),
        slug: "p1".into(),
        r#type: "post".into(),
        status: "publish".into(),
        author_id: 1,
        created_at: 100,
        modified_at: 200,
        text: "原文".into(),
        html: "<p>原文</p>".into(),
        html_hash: "h1".into(),
        excerpt: "摘要".into(),
        allow_comment: 1,
        password: String::new(),
        template: String::new(),
        sort_order: 0,
        cover_media_id: None,
        url_path: String::new(),
    };
    let id = content_create(&db, &input).await.expect("创建内容");
    fields_set(&db, id, &norm).await.expect("写字段");
    let got = fields_for_content(&db, id).await.expect("读字段");
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].name, "alpha");
    assert_eq!(got[0].value, "b");
    let map = fields_for_contents(&db, &[id, 999]).await.expect("批量读字段");
    assert_eq!(map.get(&id).map(|v| v.len()), Some(2));
    assert!(!map.contains_key(&999));
    // 整体替换：少一个字段
    fields_set(&db, id, &[("only".to_string(), "v".to_string())]).await.expect("替换字段");
    let got = fields_for_content(&db, id).await.expect("读字段");
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].name, "only");

    // 修订：快照旧版本、去重、上限裁剪、按 cid+rid 精确读取
    let c = content_by_id(&db, id).await.expect("读取").expect("存在");
    let rid1 = revision_snapshot(&db, &c, &got.iter().map(|f| (f.name.clone(), f.value.clone())).collect::<Vec<_>>(), 1, "第一次")
        .await
        .expect("快照1");
    assert!(rid1 > 0);
    let rid_dup = revision_snapshot(&db, &c, &[("only".to_string(), "v".to_string())], 1, "重复")
        .await
        .expect("去重快照");
    assert_eq!(rid_dup, rid1, "内容相同应去重");
    assert_eq!(revisions_count(&db, id).await.expect("计数"), 1);

    let mut c2 = c.clone();
    c2.title = "标题2".into();
    c2.text = "第二版".into();
    let rid2 = revision_snapshot(&db, &c2, &[], 1, "第二次").await.expect("快照2");
    assert!(rid2 > rid1);
    let list = revisions_for_content(&db, id, 10).await.expect("列表");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].id, rid2, "新的在前");
    assert_eq!(list[1].title, "标题");
    let one = revision_by_id(&db, id, rid1).await.expect("读取").expect("存在");
    assert_eq!(one.title_raw, "标题");
    assert_eq!(fields_from_json(&one.fields_json)[0], ("only".to_string(), "v".to_string()));
    assert!(revision_by_id(&db, id + 1, rid1).await.expect("错 cid").is_none());
    assert!(revision_delete(&db, id, rid1).await.expect("删除修订"));
    assert!(!revision_delete(&db, id, rid1).await.expect("重复删除"));

    // 超过 REVISION_KEEP 时只保留最新的
    for i in 0..(REVISION_KEEP + 5) {
        let mut cx = c.clone();
        cx.text = format!("v{i}");
        revision_snapshot(&db, &cx, &[], 1, "").await.expect("批量快照");
    }
    assert_eq!(revisions_count(&db, id).await.expect("裁剪后计数"), REVISION_KEEP);

    // 删除内容级联清理字段与修订
    content_delete(&db, id).await.expect("删除内容");
    assert_eq!(fields_for_content(&db, id).await.expect("字段").len(), 0);
    assert_eq!(revisions_count(&db, id).await.expect("修订"), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn kv_incr_is_atomic_under_concurrency() {
    let (dir, db) = seed_db("kvincr").await;
    // 缺失键从 0 起；非整数旧值按 0 计；负数也能自增
    assert_eq!(kv_incr(&db, "p", "hits", 1).await.expect("首次自增"), 1);
    kv_set(&db, "p", "bad", "abc", 0).await.expect("写非整数");
    assert_eq!(kv_incr(&db, "p", "bad", 2).await.expect("非整数按 0"), 2);
    assert_eq!(kv_incr(&db, "p", "hits", -3).await.expect("负增量"), -2);
    // 50 个并发自增，结果必须恰好等于 50（不丢计数）
    let mut tasks = Vec::new();
    for _ in 0..50 {
        let db2 = db.clone();
        tasks.push(tokio::spawn(async move {
            kv_incr(&db2, "p", "concurrent", 1).await.expect("并发自增")
        }));
    }
    let mut last_vals = Vec::new();
    for t in tasks {
        last_vals.push(t.await.expect("join"));
    }
    last_vals.sort_unstable();
    assert_eq!(last_vals, (1..=50).collect::<Vec<i64>>());
    assert_eq!(kv_get(&db, "p", "concurrent").await.expect("读回").as_deref(), Some("50"));
    // 不同插件 id 的计数互不影响
    assert_eq!(kv_incr(&db, "q", "concurrent", 5).await.expect("其它插件"), 5);
    let _ = std::fs::remove_dir_all(dir);
}
