//! 星标检索：LIKE 关键词为主（单表直扫，检索目的：名称/摘要/分类/标签），
//! READY 星标的向量召回作为补位（语义兜底）。语义镜像 `bookmark/search.rs`。
//!
//! Send 约束（同书签）：`search_with_vectors` 为关联函数，接收 `&Mutex<GitHubStarStore>`，
//! 锁只在同步段内短暂持有（LIKE 查询 / 详情补位），**锁不跨 await**——
//! 因 `GitHubStarStore`（rusqlite Connection 含 RefCell）非 `Sync`，
//! 持 `MutexGuard` 跨 await 会导致 Tauri 命令 future 非 `Send`。

use std::sync::Mutex;

use super::{escape_like, GitHubStar, GitHubStarSearchHit, GitHubStarStore};

impl GitHubStarStore {
    /// 关键词检索（同步；命令层/工具层调用）。LIKE 匹配 full_name/summary/category/tags，
    /// 支持 category/language/status 过滤与分页（limit/offset）。
    /// failed 星标同样可检索（结果带状态，调用方自行判断）；archived（unstar 软删）默认排除。
    pub fn search(
        &self,
        query: &str,
        category: Option<&str>,
        language: Option<&str>,
        status: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<GitHubStarSearchHit>, String> {
        let mut sql = String::from(
            "SELECT id, full_name, html_url, description, summary, category, tags, language, \
             stargazers_count, status, archived FROM github_stars \
             WHERE archived=0 AND \
             (full_name LIKE ? ESCAPE ? OR summary LIKE ? ESCAPE ? OR category LIKE ? ESCAPE ? OR tags LIKE ? ESCAPE ?)",
        );
        // 全部使用无名占位符 `?`（rusqlite 顺序绑定）
        let mut vals: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        let kw = format!("%{}%", escape_like(query));
        for _ in 0..4 {
            vals.push(Box::new(kw.clone()));
            vals.push(Box::new("\\".to_string()));
        }
        if let Some(c) = category {
            if !c.is_empty() {
                sql.push_str(" AND category = ?");
                vals.push(Box::new(c.to_string()));
            }
        }
        if let Some(l) = language {
            if !l.is_empty() {
                sql.push_str(" AND language = ?");
                vals.push(Box::new(l.to_string()));
            }
        }
        if let Some(s) = status {
            if !s.is_empty() {
                sql.push_str(" AND status = ?");
                vals.push(Box::new(s.to_string()));
            }
        }
        sql.push_str(" ORDER BY starred_at DESC LIMIT ? OFFSET ?");
        vals.push(Box::new(limit.min(50) as i64));
        vals.push(Box::new(offset as i64));

        let mut stmt = self
            .conn
            .prepare_cached(&sql)
            .map_err(|e| format!("星标检索失败: {}", e))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(vals.iter().map(|v| v.as_ref())), |r| {
                Ok(GitHubStarSearchHit {
                    id: r.get(0)?,
                    full_name: r.get(1)?,
                    html_url: r.get(2)?,
                    description: r.get(3)?,
                    summary: r.get(4)?,
                    category: r.get(5)?,
                    tags: r.get(6)?,
                    language: r.get(7)?,
                    stargazers_count: r.get(8)?,
                    status: r.get(9)?,
                    archived: r.get::<_, i64>(10)? != 0,
                })
            })
            .map_err(|e| format!("星标检索失败: {}", e))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }
}

/// LIKE ∪ 向量补位的异步检索（分段锁，Send 安全）。
/// 流程：① 锁内 LIKE（同步）→ 释放；② 无锁 embedding + 向量检索（await）；
///       ③ 锁内按 id 补位详情（同步）→ 释放。
///
/// 分页语义：LIKE 段带 limit/offset；向量补位只在结果不足 limit 时追加
/// （忽略 offset，语义为"相关度兜底"，与书签一致）。
pub async fn search_with_vectors(
    store: &Mutex<GitHubStarStore>,
    dir_path: &str,
    query: &str,
    category: Option<&str>,
    language: Option<&str>,
    status: Option<&str>,
    limit: usize,
    offset: usize,
) -> Result<Vec<GitHubStarSearchHit>, String> {
    let like_hits = {
        let s = store.lock().map_err(|e| e.to_string())?;
        s.search(query, category, language, status, limit, offset)?
    };
    if like_hits.len() >= limit {
        return Ok(like_hits);
    }
    // 向量召回补位（embedding 失败静默降级 LIKE-only）
    let embed = crate::core::db::utils::call_embedding_query(query);
    let query_vec = match embed {
        Ok(v) => v.into_iter().next().unwrap_or_default(),
        Err(e) => {
            log::warn!("[githubstars] 向量召回跳过（embedding 失败）: {}", e);
            return Ok(like_hits);
        }
    };
    if query_vec.is_empty() {
        return Ok(like_hits);
    }
    let uri = crate::core::db::utils::get_data_dir(dir_path);
    let hits = super::vector::search(&uri, &query_vec, limit as u32 * 3)
        .await
        .unwrap_or_default();
    let existing: std::collections::HashSet<String> = like_hits.iter().map(|h| h.id.clone()).collect();
    let like_len = like_hits.len();
    let mut out = like_hits;
    for hit in hits {
        if out.len() >= limit {
            break;
        }
        if existing.contains(&hit.star_id) {
            continue;
        }
        let star: Option<GitHubStar> = {
            let s = store.lock().map_err(|e| e.to_string())?;
            s.get(&hit.star_id)?
        };
        if let Some(b) = star {
            if b.archived {
                continue;
            }
            out.push(GitHubStarSearchHit {
                id: b.id.clone(),
                full_name: b.full_name,
                html_url: b.html_url,
                description: b.description,
                summary: b.summary,
                category: b.category,
                tags: b.tags,
                language: b.language,
                stargazers_count: b.stargazers_count,
                status: b.status,
                archived: b.archived,
            });
        }
    }
    log::info!(
        "[githubstars] 检索命中 {} 条（LIKE {} / 向量补位 {}）",
        out.len(), like_len, out.len().saturating_sub(like_len)
    );
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::knowledge::githubstars::{GitHubStarStore, STATUS_PENDING, STATUS_READY};

    fn open_temp() -> (tempfile::TempDir, GitHubStarStore) {
        let dir = tempfile::tempdir().expect("创建临时目录失败");
        let store = GitHubStarStore::open_for_dir(
            dir.path().to_str().unwrap(),
            dir.path().join("test.db"),
        )
        .expect("打开测试库失败");
        (dir, store)
    }

    fn star(id: &str, full_name: &str) -> GitHubStar {
        let now = GitHubStarStore::now_ms();
        let (owner, name) = full_name.split_once('/').unwrap();
        GitHubStar {
            id: id.into(),
            node_id: None,
            full_name: full_name.into(),
            owner: owner.into(),
            name: name.into(),
            html_url: format!("https://github.com/{}", full_name),
            description: Some("LangChain 应用框架".into()),
            topics: None,
            language: Some("Python".into()),
            stargazers_count: 5,
            forks_count: 0,
            license: None,
            homepage: None,
            owner_avatar: None,
            platform_hints: None,
            starred_at: Some(now),
            pushed_at: Some(now),
            category: None,
            summary: None,
            tags: None,
            embedding_text: None,
            knowledge_level: None,
            readme_path: None,
            readme_sha: None,
            status: STATUS_PENDING.into(),
            archived: false,
            last_error: None,
            revision: 1,
            last_synced_at: Some(now),
            created_at: now,
            updated_at: now,
        }
    }

    /// LIKE 命中 full_name/summary/category/tags，并支持 category/language/status 过滤与分页。
    #[test]
    fn search_hits_name_summary_category_tags_with_filters_and_paging() {
        let (_dir, store) = open_temp();
        let mut a = star("gs_a", "langchain-ai/langchain");
        a.language = Some("Python".into());
        let mut b = star("gs_b", "rust-lang/rust");
        b.language = Some("Rust".into());
        // 区分 description（共享 fixture 默认描述相同会互相污染断言）
        a.description = Some("LangChain 应用框架".into());
        b.description = Some("Rust 编译器".into());
        store.insert(&a).unwrap();
        store.insert(&b).unwrap();

        // full_name 命中
        let hits = store.search("langchain", None, None, None, 10, 0).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "gs_a");
        assert_eq!(hits[0].status, STATUS_PENDING);

        // description 不在检索字段集合内（PRD：LIKE(full_name/summary/category/tags)）
        assert_eq!(store.search("应用框架", None, None, None, 10, 0).unwrap().len(), 0);

        // 写入 summary/category/tags 后均可检索
        store
            .update_summary("gs_a", Some("大模型应用框架".into()), Some("计算机与AI".into()), Some("[\"Agent\",\"RAG\"]".into()))
            .unwrap();
        assert_eq!(store.search("大模型", None, None, None, 10, 0).unwrap().len(), 1);
        assert_eq!(store.search("计算机与AI", None, None, None, 10, 0).unwrap().len(), 1);
        assert_eq!(store.search("RAG", None, None, None, 10, 0).unwrap().len(), 1);

        // category / language / status 过滤
        assert_eq!(store.search("应用", Some("计算机与AI"), None, None, 10, 0).unwrap().len(), 1);
        assert_eq!(store.search("应用", Some("工具软件"), None, None, 10, 0).unwrap().len(), 0);
        assert_eq!(store.search("应用", None, Some("Python"), None, 10, 0).unwrap().len(), 1);
        assert_eq!(store.search("应用", None, Some("Rust"), None, 10, 0).unwrap().len(), 0);
        assert_eq!(store.search("应用", None, None, Some("ready"), 10, 0).unwrap().len(), 0);
        assert_eq!(store.search("应用", None, None, Some("pending"), 10, 0).unwrap().len(), 1);

        // 分页：两条都命中 "e"?? 用宽查询验证 limit/offset
        assert_eq!(store.search("a", None, None, None, 10, 0).unwrap().len(), 2);
        assert_eq!(store.search("a", None, None, None, 1, 1).unwrap().len(), 1);
    }

    /// failed 仍可检索（带状态）；archived（unstar 软删）不进检索结果。
    #[test]
    fn search_keeps_failed_but_excludes_archived() {
        let (_dir, store) = open_temp();
        let mut a = star("gs_a", "a/alpha");
        a.summary = Some("Alpha 工具".into());
        let mut b = star("gs_b", "b/beta");
        b.summary = Some("Beta 工具".into());
        b.archived = true;
        b.status = STATUS_READY.into();
        store.insert(&a).unwrap();
        store.insert(&b).unwrap();
        store.mark_failed("gs_a", "LLM 摘要失败").unwrap();

        let hits = store.search("工具", None, None, None, 10, 0).unwrap();
        assert_eq!(hits.len(), 1, "archived 排除，failed 保留");
        assert_eq!(hits[0].id, "gs_a");
        assert_eq!(hits[0].status, "failed");
    }

    /// LIKE 通配符转义：用户输入的 % 不应放大匹配范围。
    #[test]
    fn search_escapes_like_wildcards() {
        let (_dir, store) = open_temp();
        let a = star("gs_a", "a/percent");
        store.insert(&a).unwrap();
        // `%` 被转义为字面量：不应命中任何行
        assert_eq!(store.search("%", None, None, None, 10, 0).unwrap().len(), 0);
        assert_eq!(store.search("perc", None, None, None, 10, 0).unwrap().len(), 1);
    }
}
