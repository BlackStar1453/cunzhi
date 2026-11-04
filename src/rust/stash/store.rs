//! 寄存项的读写（ADR-0004）：每项一个 JSON 文件，由 `~/.claude/scripts/stash.sh` 写入。
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StashEntry {
    pub id: String,
    /// 项目根的绝对路径
    pub project: String,
    /// 交接文档，相对项目根
    pub doc: String,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub branch: String,
    /// RFC 3339，带时区
    pub created_at: String,
}

/// 默认登记目录：与 config.json 同根（macOS 是 `~/Library/Application Support/cunzhi/stash`）。
pub fn default_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("cunzhi").join("stash"))
}

/// 列出目录里的寄存项，最新的在前。目录不存在、文件坏了都跳过，不报错。
pub fn list_in(dir: &Path) -> Vec<StashEntry> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut items: Vec<StashEntry> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "json")
                && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .filter_map(|s| serde_json::from_str::<StashEntry>(&s).ok())
        .collect();
    // 按时间点比较（不同时区的字符串不能直接比），解析不了的排最后
    let key = |e: &StashEntry| chrono::DateTime::parse_from_rfc3339(&e.created_at).ok();
    items.sort_by(|a, b| key(b).cmp(&key(a)).then_with(|| b.id.cmp(&a.id)));
    items
}

/// id 只允许出现在文件名里的字符，防止 `../` 删到目录外。
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
}

/// 删除一项登记（交接文档本身不动）。
pub fn remove_in(dir: &Path, id: &str) -> Result<(), String> {
    if !valid_id(id) {
        return Err(format!("寄存编号不合法: {id}"));
    }
    std::fs::remove_file(dir.join(format!("{id}.json"))).map_err(|e| format!("删除寄存失败: {e}"))
}

/// 按 id 找一项。
pub fn find_in(dir: &Path, id: &str) -> Option<StashEntry> {
    list_in(dir).into_iter().find(|e| e.id == id)
}

/// 读交接文档正文。
pub fn read_doc(entry: &StashEntry) -> Result<String, String> {
    let path = Path::new(&entry.project).join(&entry.doc);
    std::fs::read_to_string(&path).map_err(|e| format!("读不到交接文档 {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &Path, id: &str, created_at: &str) {
        let e = StashEntry {
            id: id.into(),
            project: "/p".into(),
            doc: "d.md".into(),
            title: format!("t-{id}"),
            summary: String::new(),
            branch: String::new(),
            created_at: created_at.into(),
        };
        fs::write(dir.join(format!("{id}.json")), serde_json::to_string(&e).unwrap()).unwrap();
    }

    #[test]
    fn list_sorts_newest_first_and_skips_junk() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        write(d, "a", "2026-11-01T10:00:00+08:00");
        write(d, "b", "2026-11-03T10:00:00+08:00");
        fs::write(d.join("bad.json"), "{not json").unwrap();
        fs::write(d.join(".c.json.tmp"), "{}").unwrap();
        fs::write(d.join("note.txt"), "x").unwrap();
        let ids: Vec<_> = list_in(d).into_iter().map(|e| e.id).collect();
        assert_eq!(ids, vec!["b", "a"]);
    }

    #[test]
    fn list_missing_dir_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(list_in(&tmp.path().join("nope")).is_empty());
    }

    #[test]
    fn summary_and_branch_are_optional() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(
            tmp.path().join("x.json"),
            r#"{"id":"x","project":"/p","doc":"d.md","title":"t","created_at":"2026-11-04T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(list_in(tmp.path())[0].summary, "");
    }

    #[test]
    fn remove_deletes_only_that_entry() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a", "2026-11-01T10:00:00+08:00");
        write(tmp.path(), "b", "2026-11-02T10:00:00+08:00");
        remove_in(tmp.path(), "a").unwrap();
        let ids: Vec<_> = list_in(tmp.path()).into_iter().map(|e| e.id).collect();
        assert_eq!(ids, vec!["b"]);
    }

    #[test]
    fn remove_rejects_path_traversal() {
        let tmp = tempfile::tempdir().unwrap();
        let inner = tmp.path().join("stash");
        fs::create_dir(&inner).unwrap();
        fs::write(tmp.path().join("victim.json"), "{}").unwrap();
        assert!(remove_in(&inner, "../victim").is_err());
        assert!(tmp.path().join("victim.json").exists());
    }

    #[test]
    fn read_doc_joins_project_and_doc() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join(".handoff")).unwrap();
        fs::write(tmp.path().join(".handoff/x.md"), "# 交接").unwrap();
        let mut e = StashEntry {
            id: "x".into(),
            project: tmp.path().to_string_lossy().into(),
            doc: ".handoff/x.md".into(),
            title: "t".into(),
            summary: String::new(),
            branch: String::new(),
            created_at: String::new(),
        };
        assert_eq!(read_doc(&e).unwrap(), "# 交接");
        e.doc = "gone.md".into();
        assert!(read_doc(&e).is_err());
    }
}
