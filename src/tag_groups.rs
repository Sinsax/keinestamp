//! 项目级流程与标签配置。
//!
//! 两级配置：
//! - 全局默认：本机应用配置目录的 `tag-groups.toml`（设置 → 标签 编辑）；
//! - 项目覆盖：项目内 `.keinestamp/tags.toml`（时间线工具栏「项目流程与标签」编辑）；
//!   项目文件存在时优先，删除即恢复跟随全局；都没有时回落到内置默认（仅 Blender 流程）。
//! 项目配置文件为程序私有产物，被 `.loreignore` 整体排除、不入库。

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagGroup {
    pub id: String,
    pub label: String,
    pub tags: Vec<String>,
}

/// 配置文件首行注释（人工可读；解析 TOML 时注释会被忽略）。
/// 运行期取文案（const 无法调用 i18n，语言切换后新写入的文件即跟随）。
fn tag_groups_header() -> String {
    crate::i18n::t("err.tags.fileHeader")
}

fn global_tag_groups_header() -> String {
    crate::i18n::t("err.tags.globalFileHeader")
}

/// tags.toml 的包装结构。
///
/// TOML 根必须是表（table），不能直接是数组，所以流程列表放进 `[[flows]]` 数组表。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TagGroupsFile {
    #[serde(default)]
    flows: Vec<TagGroup>,
}

/// 默认流程：仅 Blender。
pub fn default_tag_groups() -> Vec<TagGroup> {
    vec![TagGroup {
        id: "blender".to_string(),
        label: "Blender".to_string(),
        tags: vec![
            "建模".to_string(),
            "UV拆分".to_string(),
            "绑定".to_string(),
            "贴图".to_string(),
            "修复".to_string(),
        ],
    }]
}

pub fn tag_groups_path(project_root: &Path) -> PathBuf {
    project_root.join(".keinestamp").join("tags.toml")
}

/// 全局流程与标签配置文件（本机应用配置目录，与 app-config.toml 同级）。
/// 作为所有未自定义项目的默认；保存设置 → 标签 时写入。
pub fn global_tag_groups_path() -> PathBuf {
    crate::app_config::default_app_config_path()
        .parent()
        .map(|p| p.join("tag-groups.toml"))
        .unwrap_or_else(|| PathBuf::from("tag-groups.toml"))
}

/// 规范化流程列表：trim、丢弃空 id/label、id 去重（保留首个）、组内标签去重去空。
/// 允许流程的 tags 为空（用户只使用自定义标签）。规范化为空时回落默认 Blender 流程。
pub fn normalize_tag_groups(groups: Vec<TagGroup>) -> Vec<TagGroup> {
    let mut out: Vec<TagGroup> = Vec::with_capacity(groups.len());
    let mut seen_ids: HashSet<String> = HashSet::new();
    for group in groups {
        let id = group.id.trim().to_string();
        let label = group.label.trim().to_string();
        if id.is_empty() || label.is_empty() {
            continue;
        }
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        let mut tags: Vec<String> = Vec::with_capacity(group.tags.len());
        let mut seen_tags: HashSet<String> = HashSet::new();
        for tag in group.tags {
            let tag = tag.trim().to_string();
            if tag.is_empty() {
                continue;
            }
            if seen_tags.insert(tag.clone()) {
                tags.push(tag);
            }
        }
        out.push(TagGroup { id, label, tags });
    }
    if out.is_empty() {
        default_tag_groups()
    } else {
        out
    }
}

/// 读一个流程配置文件：不存在/读取失败/解析失败 → None（调用方决定回落什么）。
fn read_groups_file(path: &Path) -> Option<Vec<TagGroup>> {
    if !path.exists() {
        return None;
    }
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "[debug] 读取流程配置失败（{:?}），降级为默认 Blender 流程: {e}",
                path
            );
            return None;
        }
    };
    match toml::from_str::<TagGroupsFile>(&content) {
        Ok(file) => Some(normalize_tag_groups(file.flows)),
        Err(e) => {
            eprintln!(
                "[debug] 解析流程配置失败（{:?}），降级为默认 Blender 流程: {e}",
                path
            );
            None
        }
    }
}

/// 读取项目流程配置（项目级覆盖；文件不存在/损坏 → 内置默认）。
/// 要拿“实际生效”的配置（项目覆盖 → 全局 → 内置默认），用 `load_effective_tag_groups`。
pub fn load_tag_groups(project_root: &Path) -> Result<Vec<TagGroup>> {
    Ok(read_groups_file(&tag_groups_path(project_root)).unwrap_or_else(default_tag_groups))
}

/// 从指定路径读取全局配置（测试可传临时路径），损坏/缺失回落内置默认。
fn load_global_tag_groups_from(path: &Path) -> Vec<TagGroup> {
    read_groups_file(path).unwrap_or_else(default_tag_groups)
}

/// 读取全局默认流程与标签（设置 → 标签 显示的就是这份）。
pub fn load_global_tag_groups() -> Vec<TagGroup> {
    load_global_tag_groups_from(&global_tag_groups_path())
}

fn write_groups_file(path: &Path, groups: &[TagGroup], header: &str) -> Result<Vec<TagGroup>> {
    let normalized = normalize_tag_groups(groups.to_vec());
    let file = TagGroupsFile {
        flows: normalized.clone(),
    };
    let body = toml::to_string(&file).context("failed to serialize tag groups")?;
    let content = format!("{}\n{body}", header);
    crate::process_util::atomic_write(path, content.as_bytes())
        .with_context(|| format!("failed to write tag groups {:?}", path))?;
    Ok(normalized)
}

/// 规范化后写入项目流程配置（项目级覆盖），返回实际写入的列表（前端用它刷新 UI）。
pub fn save_tag_groups(project_root: &Path, groups: &[TagGroup]) -> Result<Vec<TagGroup>> {
    write_groups_file(&tag_groups_path(project_root), groups, &tag_groups_header())
}

/// 规范化后写入全局默认流程配置（本机所有项目共享的默认）。
pub fn save_global_tag_groups(groups: &[TagGroup]) -> Result<Vec<TagGroup>> {
    write_groups_file(&global_tag_groups_path(), groups, &global_tag_groups_header())
}

/// 实际生效的流程与标签：项目级覆盖存在 → 项目配置；否则 → 全局默认（未设置则内置默认）。
pub fn load_effective_tag_groups(project_root: &Path) -> Result<Vec<TagGroup>> {
    if tag_groups_path(project_root).exists() {
        load_tag_groups(project_root)
    } else {
        Ok(load_global_tag_groups())
    }
}

/// 删除项目级覆盖，之后跟随全局默认（文件不存在也视为成功）。
pub fn clear_project_tag_groups(project_root: &Path) -> Result<()> {
    let path = tag_groups_path(project_root);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("failed to remove tag groups {:?}", path)),
    }
}

/// 把标签追加进指定流程（纯内存操作）；返回是否有新增。
fn append_missing_tags(
    groups: &mut [TagGroup],
    category_id: Option<&str>,
    tags: &[String],
) -> bool {
    let Some(category_id) = category_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let new_tags: Vec<String> = tags
        .iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    if new_tags.is_empty() {
        return false;
    }
    let Some(group) = groups.iter_mut().find(|g| g.id == category_id) else {
        return false;
    };
    let mut changed = false;
    for tag in new_tags {
        if !group.tags.iter().any(|existing| existing == &tag) {
            group.tags.push(tag);
            changed = true;
        }
    }
    changed
}

/// 记录成功后，把本次使用的自定义标签补进对应流程（只写本项目 `.keinestamp/tags.toml`）。
///
/// - 没有流程 id / 流程不在当前项目配置中 → 不操作，返回 `Ok(false)`
/// - 标签为空或全部已存在 → 不写文件，返回 `Ok(false)`
/// - 有新增标签 → 保存并返回 `Ok(true)`
///
/// 默认预设（`default_tag_groups`）不会被修改，其他项目也不受影响——新增标签只属于当前项目。
pub fn ensure_tags_in_group(
    project_root: &Path,
    category_id: Option<&str>,
    tags: &[String],
) -> Result<bool> {
    // 基线用实际生效配置（项目覆盖/全局/默认）；一旦写入就形成项目级覆盖，
    // 不修改全局配置，也不影响其他项目。
    let mut groups = load_effective_tag_groups(project_root)?;
    if !append_missing_tags(&mut groups, category_id, tags) {
        return Ok(false);
    }
    save_tag_groups(project_root, &groups)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    /// 每个测试独立临时目录（pid + 自增序号，避免同进程并行测试撞名）。
    fn temp_project(tag: &str) -> PathBuf {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "keinestamp_tags_{}_{}_{}",
            tag,
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    fn group(id: &str, label: &str, tags: &[&str]) -> TagGroup {
        TagGroup {
            id: id.to_string(),
            label: label.to_string(),
            tags: tags.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn test_default_is_single_blender_flow() {
        let groups = default_tag_groups();
        assert_eq!(groups.len(), 1, "默认只应有一个流程");
        assert_eq!(groups[0].id, "blender");
        assert_eq!(groups[0].label, "Blender");
        assert!(!groups[0].tags.is_empty(), "默认流程标签不应为空");
    }

    #[test]
    fn test_load_missing_returns_default() -> Result<()> {
        let dir = temp_project("missing");
        let groups = load_tag_groups(&dir)?;
        assert_eq!(groups, default_tag_groups());
        cleanup(&dir);
        Ok(())
    }

    #[test]
    fn test_save_load_roundtrip() -> Result<()> {
        let dir = temp_project("roundtrip");
        let input = vec![
            group("blender", "Blender", &["建模", "UV拆分", "绑定"]),
            group("custom", "自定义流程", &["草图", "上色"]),
        ];
        let saved = save_tag_groups(&dir, &input)?;
        assert_eq!(saved, input, "返回值应与输入一致（已规范化）");

        let path = tag_groups_path(&dir);
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(
            content.contains("[[flows]]"),
            "文件应为 [[flows]] 数组表格式，实际内容：\n{content}"
        );
        assert!(content.contains(&tag_groups_header()), "文件应含说明注释");

        let loaded = load_tag_groups(&dir)?;
        assert_eq!(loaded, saved, "save → load 应保持内容一致");
        cleanup(&dir);
        Ok(())
    }

    #[test]
    fn test_normalize_trims_and_drops_invalid() {
        // trim id/label/tags；空 id、空 label 丢弃
        let input = vec![
            group("  blender  ", "  Blender  ", &[" 建模 ", "UV拆分"]),
            group("   ", "空 id", &["x"]),
            group("empty_label", "   ", &["y"]),
        ];
        let out = normalize_tag_groups(input);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "blender");
        assert_eq!(out[0].label, "Blender");
        assert_eq!(out[0].tags, vec!["建模".to_string(), "UV拆分".to_string()]);
    }

    #[test]
    fn test_normalize_duplicate_ids_keep_first() {
        let input = vec![
            group("blender", "Blender", &["建模"]),
            group("blender", "第二个 Blender", &["贴图"]),
        ];
        let out = normalize_tag_groups(input);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].label, "Blender", "重复 id 应保留第一个");
        assert_eq!(out[0].tags, vec!["建模".to_string()]);
    }

    #[test]
    fn test_normalize_dedupes_tags_and_allows_empty_tags() {
        let input = vec![
            group(
                "blender",
                "Blender",
                &["建模", "建模", "  ", " 贴图 ", "贴图"],
            ),
            group("empty", "自定义流程", &[]),
        ];
        let out = normalize_tag_groups(input);
        assert_eq!(out.len(), 2);
        assert_eq!(
            out[0].tags,
            vec!["建模".to_string(), "贴图".to_string()],
            "组内标签去重（保留首个出现顺序）并去空"
        );
        assert!(out[1].tags.is_empty(), "允许 tags 为空的流程");
    }

    #[test]
    fn test_normalize_empty_falls_back_to_default() {
        assert_eq!(
            normalize_tag_groups(Vec::new()),
            default_tag_groups(),
            "规范化为空应回落默认流程"
        );
        let only_invalid = vec![group("", "", &[]), group("x", "  ", &["a"])];
        assert_eq!(normalize_tag_groups(only_invalid), default_tag_groups());
    }

    #[test]
    fn test_load_corrupted_degrades_to_default() -> Result<()> {
        let dir = temp_project("corrupted");
        let path = tag_groups_path(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"this is not toml [[[ ???").unwrap();
        let groups = load_tag_groups(&dir)?;
        assert_eq!(groups, default_tag_groups(), "损坏文件应降级为默认流程");
        cleanup(&dir);
        Ok(())
    }

    #[test]
    fn test_load_wrong_shape_degrades_to_default() -> Result<()> {
        let dir = temp_project("wrongshape");
        let path = tag_groups_path(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // 合法 TOML，但结构不符合 TagGroupsFile（flows 不是数组表）
        std::fs::write(&path, b"flows = 42\n").unwrap();
        let groups = load_tag_groups(&dir)?;
        assert_eq!(groups, default_tag_groups());
        cleanup(&dir);
        Ok(())
    }

    #[test]
    fn test_ensure_tags_in_group_adds_only_to_project_flow() -> Result<()> {
        let dir = temp_project("ensure");
        let input = vec![
            group("blender", "Blender", &["建模"]),
            group("paint", "绘画", &["上色"]),
        ];
        save_tag_groups(&dir, &input)?;

        // 新标签追加到 paint，其他流程不被动
        assert!(ensure_tags_in_group(
            &dir,
            Some("paint"),
            &["厚涂".to_string(), "厚涂".to_string()],
        )?);
        let loaded = load_tag_groups(&dir)?;
        assert_eq!(loaded[1].tags, vec!["上色".to_string(), "厚涂".to_string()]);
        assert_eq!(loaded[0].tags, vec!["建模".to_string()]);

        // 已存在 → 不重复写入
        assert!(!ensure_tags_in_group(&dir, Some("paint"), &["厚涂".to_string()])?);
        // 无流程 / 未知流程 / 空标签 → 不操作
        assert!(!ensure_tags_in_group(&dir, None, &["新标签".to_string()])?);
        assert!(!ensure_tags_in_group(&dir, Some("nope"), &["新标签".to_string()])?);
        assert!(!ensure_tags_in_group(&dir, Some("paint"), &["  ".to_string()])?);
        // 默认预设不受影响
        assert!(!default_tag_groups()[0].tags.iter().any(|t| t == "厚涂"));
        cleanup(&dir);
        Ok(())
    }

    #[test]
    fn test_append_tags_and_save_creates_project_file() -> Result<()> {
        let dir = temp_project("ensure_default");
        // 项目没有 tags.toml 时，自定义标签基于传入/生效配置追加后写项目级覆盖
        let mut groups = default_tag_groups();
        assert!(append_missing_tags(&mut groups, Some("blender"), &["手绘".to_string()]));
        assert!(!append_missing_tags(&mut groups, Some("blender"), &["手绘".to_string()]));
        save_tag_groups(&dir, &groups)?;
        assert!(tag_groups_path(&dir).exists());
        let loaded = load_tag_groups(&dir)?;
        assert_eq!(loaded[0].tags.last().map(String::as_str), Some("手绘"));
        // 内置默认不含该标签（全局/其他项目不受影响）
        assert!(!default_tag_groups()[0].tags.iter().any(|t| t == "手绘"));
        cleanup(&dir);
        Ok(())
    }

    #[test]
    fn test_global_file_roundtrip_and_effective_precedence() -> Result<()> {
        let dir = temp_project("global");
        let gpath = dir.join("tag-groups.toml");
        // 未设置全局文件 → 内置默认
        assert_eq!(load_global_tag_groups_from(&gpath), default_tag_groups());
        let global_groups = vec![group("globalflow", "全局流程", &["全局标签"])];
        write_groups_file(&gpath, &global_groups, &global_tag_groups_header())?;
        assert_eq!(load_global_tag_groups_from(&gpath)[0].id, "globalflow");
        // 项目覆盖存在时优先于全局；清掉项目覆盖后文件不存在（恢复跟随全局）
        let project = temp_project("global_proj");
        save_tag_groups(&project, &[group("local", "项目流程", &[])])?;
        assert_eq!(load_effective_tag_groups(&project)?[0].id, "local");
        clear_project_tag_groups(&project)?;
        assert!(!tag_groups_path(&project).exists());
        cleanup(&project);
        cleanup(&dir);
        Ok(())
    }
}
