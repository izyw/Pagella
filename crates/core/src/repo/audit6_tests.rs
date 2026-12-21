use super::*;
use crate::db::Db;

// 审计 #6：LIKE 转义——q 里的 %/_/\ 按字面匹配，不再当通配符放大结果集；
// totp_claim_step 同验证码二次提交被拒（last_step 原子更新逻辑直测）。
#[tokio::test]
async fn audit6_like_escape_and_totp_claim() {
    assert_eq!(like_pattern("a%b_c\\d"), "%a\\%b\\_c\\\\d%");
    // 与 mod tests 的 seed_db 同口径（本测试模块在文件末尾，无法直接复用其私有 helper）。
    let dir = std::env::temp_dir().join(format!(
        "pagella-core-audit6-{}-{}",
        std::process::id(),
        crate::util::random_hex(4)
    ));
    std::fs::create_dir_all(&dir).expect("创建临时目录");
    let db = Db::connect(&dir.join("blog.db"), 5000).await.expect("连接测试库");
    assert_eq!(db.migrate().await.expect("迁移"), crate::version::SCHEMA_VERSION);
    sqlx::query("INSERT INTO users(id, name, slug, mail, password_hash, role, created_at) VALUES(1,'t','t','t@example.com','x','admin',1)")
        .execute(&db.pool)
        .await
        .expect("插入测试用户");
    let mk = |slug: &str, title: &str, text: &str| ContentInput {
        title: title.into(),
        title_raw: title.into(),
        slug: slug.into(),
        r#type: "post".into(),
        status: "draft".into(),
        author_id: 1,
        created_at: 1,
        modified_at: 1,
        text: text.into(),
        html: String::new(),
        html_hash: "h".into(),
        excerpt: String::new(),
        allow_comment: 0,
        password: String::new(),
        template: String::new(),
        sort_order: 0,
        cover_media_id: None,
        url_path: String::new(),
        lang: String::new(),
        translation_key: String::new(),
    };
    content_create(&db, &mk("p1", "100% 覆盖率", "正文")).await.expect("建文1");
    content_create(&db, &mk("p2", "普通标题", "正文")).await.expect("建文2");
    // 字面 % 搜索只命中 p1（未转义时会命中全部）
    let (rows, total) = admin_list_contents(&db, "post", None, Some("%"), 10, 0).await.expect("列表");
    assert_eq!(total, 1, "字面 % 应只命中含 % 的标题");
    assert_eq!(rows[0].slug, "p1");
    let (_, total2) = admin_list_contents(&db, "post", None, Some("_"), 10, 0).await.expect("列表_");
    assert_eq!(total2, 0, "字面 _ 不应命中任意单字符标题");
    let (_, total3) = admin_list_contents(&db, "post", None, Some("普通"), 10, 0).await.expect("列表普通");
    assert_eq!(total3, 1);

    // 评论搜索同样转义
    comment_insert(&db, &CommentInput {
        cid: 1,
        parent_id: 0,
        author_id: 0,
        author: "a%b".into(),
        mail: String::new(),
        url: String::new(),
        ip_prefix: "0.0.0".into(),
        agent: String::new(),
        text: "x".into(),
        status: "approved".into(),
    })
    .await
    .expect("评论");
    let (_, ctotal) = comments_admin(&db, None, None, Some("%"), 10, 0).await.expect("评论列表");
    assert_eq!(ctotal, 1, "评论字面 % 只命中字面行");

    // TOTP 防重放：同一 step 认领一次成功、再认领（含更旧步）失败；启停清零后可再认领。
    assert!(totp_claim_step(&db, 1, 100).await.expect("认领1"));
    assert!(!totp_claim_step(&db, 1, 100).await.expect("认领1重"), "同 step 二次提交应判重放");
    assert!(!totp_claim_step(&db, 1, 99).await.expect("认领旧"), "更旧 step 应拒绝");
    assert!(totp_claim_step(&db, 1, 101).await.expect("认领新"));
    user_set_totp(&db, 1, "JBSWY3DPEHPK3PXP", true).await.expect("启用清零");
    let u = user_by_id(&db, 1).await.expect("读用户").expect("存在");
    assert_eq!(u.totp_last_step, 0, "启停应清零 last_step");
    assert!(totp_claim_step(&db, 1, 100).await.expect("清零后可再认领"));
    set_user_totp_enabled(&db, 1, false).await.expect("停用清零");
    let u2 = user_by_id(&db, 1).await.expect("读用户2").expect("存在");
    assert_eq!(u2.totp_last_step, 0);
    let _ = std::fs::remove_dir_all(dir);
}
