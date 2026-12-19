use crate::lore_backend::{self, LoreState, LoreStatusLine};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// 回退/恢复操作进行中标记。
/// `get_rollback_state` 的“HEAD 已前进 → 自动清理回退态”逻辑不能在正常恢复过程中触发：
/// 恢复先把 HEAD reset 回头退前、最后才清 marker，中间窗口会被轮询误判为异常残留并并发清理。
static ROLLBACK_OP_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// 是否正在执行回退/恢复（供 get_rollback_state 判断是否应跳过自动清理）。
pub fn rollback_operation_in_progress() -> bool {
    ROLLBACK_OP_IN_PROGRESS.load(Ordering::SeqCst)
}

struct RollbackOpGuard;

impl RollbackOpGuard {
    fn new() -> Self {
        ROLLBACK_OP_IN_PROGRESS.store(true, Ordering::SeqCst);
        Self
    }
}

impl Drop for RollbackOpGuard {
    fn drop(&mut self) {
        ROLLBACK_OP_IN_PROGRESS.store(false, Ordering::SeqCst);
    }
}

pub fn changed_files(project_root: &Path, hidden: &[String]) -> Result<Vec<LoreStatusLine>> {
    // 从同一份 status 输出里取 HEAD 签名，D 行校验不再额外 spawn `status --revision-only`
    let (head, raw_lines) = lore_backend::status_with_revision(project_root)?;
    let mut lines: Vec<LoreStatusLine> = raw_lines
        .into_iter()
        .filter(|f| !crate::hidden::is_hidden(&f.path, hidden))
        // 目录行（`A out/`）需过滤：lore 把目录作为一等条目，空目录/未跟踪目录都会出
        // 目录行 → 变更面板出现"幻影文件"。文件行足以在树中呈现目录节点；与 record/
        // commit_files 的过滤语义一致（四层防御第 2 层）
        .filter(|f| !f.path.ends_with('/'))
        .collect();
    // 防御：Lore 个别场景可能把未跟踪内容（如未跟踪目录）的删除报成 D。
    // 只有当前 HEAD 树中真实存在的路径才算“已删除”；不在树中的删除应静默消失。
    if lines.iter().any(|f| f.state == LoreState::Deleted) {
        if let Some(head) = head {
            if head.is_empty() || head.chars().all(|c| c == '0') {
                // 空仓库（尚无提交）没有 HEAD 树 → 任何 D 都是幻影（2026-10 复核 P2）
                lines.retain(|f| f.state != LoreState::Deleted);
            } else if let Ok(tree_files) = dump_tree_files(project_root, &head) {
                let tree: HashSet<String> = tree_files.into_iter().collect();
                lines.retain(|f| f.state != LoreState::Deleted || tree.contains(&f.path));
            }
        }
    }
    Ok(lines)
}

pub fn record(
    project_root: &Path,
    message: &str,
    tag: Option<&str>,
    selected: Option<&[String]>,
    hidden: &[String],
) -> Result<String> {
    record_with_category(project_root, message, tag, None, None, selected, hidden)
}

/// 带流程分类和多标签的记录（流程如 blender / 自定义流程）。
pub fn record_with_category(
    project_root: &Path,
    message: &str,
    tag: Option<&str>,
    tag_category: Option<&str>,
    tags: Option<&[String]>,
    selected: Option<&[String]>,
    hidden: &[String],
) -> Result<String> {
    // 回退状态下：X 删除的文件由用户显式勾选后才提交；不再无条件纳入。
    // 回退本身已把这些文件从工作区移除（工作区 = X 的精确内容），因此未勾选时它们保持为未提交的 D。
    let marker = crate::timeline::read_marker(project_root)?;
    let delete_files: Vec<String> = match &marker {
        Some(m) => m
            .deleted_files
            .iter()
            .filter(|p| !crate::hidden::is_hidden(p, hidden))
            .cloned()
            .collect(),
        None => Vec::new(),
    };
    let mut paths: Vec<String> = match selected {
        None => changed_files(project_root, hidden)?
            .into_iter()
            .map(|f| f.path)
            .collect(),
        Some(sel) => {
            let selected_paths: Vec<String> = sel
                .iter()
                .filter(|p| !crate::hidden::is_hidden(p, hidden))
                .cloned()
                .collect();
            // 回退状态下，用户没有额外勾选文件时，默认接受全部“回退检出”改动。
            // 这样“回退后不做修改直接记录”也能成功（把检出内容作为新版本提交）。
            if selected_paths.is_empty() {
                if let Some(m) = &marker {
                    m.change_files
                        .iter()
                        .filter(|p| !crate::hidden::is_hidden(p, hidden))
                        .cloned()
                        .collect()
                } else {
                    selected_paths
                }
            } else {
                selected_paths
            }
        }
    };
    // 目录路径丢弃（`lore stage <目录>` = stage 目录下全部 dirty 文件——勾选 UI 的目录
    // 残留会让未勾选文件被提交；stage 必须逐文件路径）。目录由前端树展示，不参与提交。
    // 同时过滤“没有尾斜杠但实际是目录”的路径（前端树节点可能不带斜杠）。
    paths.retain(|p| !p.ends_with('/') && !project_root.join(p).is_dir());
    // 过滤“已删除目录”的路径：目录被删后不在磁盘上，但若它是 HEAD 树中某些文件的前缀，
    // 说明它仍是 Lore 视角的目录，绝不能作为目录路径 stage（否则会带入整个目录的删除/内容）。
    if selected.is_some() {
        if let Ok(head) = lore_backend::current_revision(project_root) {
            if let Ok(head_files) = dump_tree_files(project_root, &head) {
                let head_set: HashSet<&str> = head_files.iter().map(String::as_str).collect();
                paths.retain(|p| !head_set.iter().any(|f| f.starts_with(&format!("{}/", p))));
            }
        }
    }
    // 另外过滤选择列表中互为前缀的目录项（如 `refer/A` 与 `refer/A/x.png` 同时存在时只留文件）
    let path_snapshot = paths.clone();
    paths.retain(|p| {
        !path_snapshot
            .iter()
            .any(|q| q != p && q.starts_with(&format!("{}/", p)))
    });
    eprintln!(
        "[debug] record_with_category: selected={:?} paths_after_filter={:?}",
        selected, paths
    );
    // .loreignore 自动记录由 commit_files 统一处理（UI 隐藏它，但每次提交强制携带其变更进历史）
    let tags_meta = tags.map(|t| t.join(",")).filter(|s| !s.is_empty());
    let mut meta: Vec<(&str, &str)> = vec![("kind", "user")];
    if let Some(t) = tag {
        meta.push(("tag", t));
    }
    if let Some(c) = tag_category {
        meta.push(("tag_category", c));
    }
    if let Some(ref tags_str) = tags_meta {
        meta.push(("tags", tags_str.as_str()));
    }
    let rev = if paths.is_empty() {
        // 空提交 / 纯里程碑：Lore 不支持真正空提交，用私有 marker 制造可提交改动
        lore_backend::commit_empty(project_root, message, &meta)?
    } else {
        // 仅当用户显式勾选了回退删除文件时，物理删除它以形成 D 提交
        for p in &delete_files {
            if paths.contains(p) {
                let _ = std::fs::remove_file(project_root.join(p));
            }
        }
        lore_backend::commit_files(project_root, message, &meta, &paths)?
    };
    // 本次记录用到的自定义标签：记录成功后补进所选流程的项目级配置（不碰默认预设）。
    // 失败只警告——提交已落库，不能因为标签配置写失败把记录报成失败。
    let used_tags: Vec<String> = tags
        .map(|list| list.to_vec())
        .or_else(|| tag.map(|t| vec![t.to_string()]))
        .unwrap_or_default();
    if !used_tags.is_empty() {
        if let Err(e) = crate::tag_groups::ensure_tags_in_group(project_root, tag_category, &used_tags) {
            eprintln!("[record] 同步项目流程标签失败（降级为警告）: {e}");
        }
    }
    // 提交已经落库：重建时间线失败不能把整个记录报成失败——否则用户重试会
    // 产生一条空记录/重复记录（审查 P1-4）。下次记录或打开项目时会再次重建。
    if let Err(e) = crate::timeline::rebuild_cache(project_root) {
        eprintln!("[record] {}", crate::i18n::tf("err.debug.timelineRebuildFailed", &[("rev", rev.as_str()), ("error", &e.to_string())]));
    }
    Ok(rev)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackState {
    pub active: bool,
    pub revision: Option<String>,
}

pub fn rollback_state(project_root: &Path) -> Result<RollbackState> {
    Ok(match crate::timeline::read_marker(project_root)? {
        Some(m) => RollbackState {
            active: true,
            revision: Some(m.rollback_point),
        },
        None => RollbackState {
            active: false,
            revision: None,
        },
    })
}

/// 回退（v1 语义定稿）：选择 X 回退 = 回退到 X 的父记录（X-1），
/// X 相对 X-1 的改动作为真实未提交修改应用回工作区：
/// - M/A 文件：写回 X 版本内容（状态"回退改动"，可勾选可记录）
/// - D 文件：磁盘保留（状态"回退删除"，只读；记录时算删除）
/// 回退前未提交改动暂存（rollback-backup/，恢复时取回）。
/// 首条记录（无父）特例：reset 到自身——工作区还原为该记录内容
/// （该记录相对"空"的改动检出后与 HEAD 一致，自然无差异）。
/// 从指定 revision 写回单个文件到工作区（检出写回 / 失败还原用）。
/// lore file write 不创建父目录（export_files 同）→ 先建父目录；且 `--output` 不允许覆盖
/// 已存在文件（实测 invalid path）→ 先删再写。
fn write_back(project_root: &Path, path: &str, revision: &str) -> Result<()> {
    let target = project_root.join(path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(&target);
    lore_backend::run_lore(
        project_root,
        &[
            "file",
            "write",
            "--path",
            path,
            "--revision",
            revision,
            "--output",
            target.to_string_lossy().as_ref(),
        ],
    )?;
    Ok(())
}

/// 批量把多个路径还原到指定 revision（`file reset --revision <rev> <paths>...`）。
/// `file reset` 支持一次传多个路径，能避免回退/恢复时逐文件 spawn lore 进程的开销。
/// 与 `write_back` 一样不创建父目录，调用前须先 `create_dir_all`。
fn reset_files_to(project_root: &Path, revision: &str, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    for p in paths {
        if let Some(parent) = project_root.join(p).parent() {
            std::fs::create_dir_all(parent)?;
        }
    }
    lore_backend::run_lore_paths(project_root, &["file", "reset", "--revision", revision], paths)?;
    Ok(())
}

/// 指定 revision 的树文件列表（`repository dump --revision`），过滤 `.keinestamp/`、`.loreignore`
/// 与目录行。dump 行格式 `<path> id <N> ... addr ...`——**路径可能含空格**（`x 拷贝.png`）→
/// 用 `" id "` 分隔取完整路径（split_whitespace 会截断）；` addr ` 区分文件行（目录行无 addr）。
fn dump_tree_files(project_root: &Path, revision: &str) -> Result<Vec<String>> {
    let out = lore_backend::run_lore(
        project_root,
        &["repository", "dump", "--revision", revision],
    )?;
    let mut files: Vec<String> = Vec::new();
    for line in out.lines() {
        if !line.contains(" addr ") {
            continue;
        }
        let Some(sep) = line.find(" id ") else {
            continue;
        };
        let path = &line[..sep];
        if path.ends_with('/')
            || path.starts_with(".keinestamp/")
            || path == crate::hidden::LOREIGNORE
        {
            continue;
        }
        files.push(path.to_string());
    }
    // 前缀匹配：某路径是其他路径的前缀 → 目录行（无 / 结尾的情况），丢弃
    Ok(files
        .iter()
        .filter(|p| {
            !files
                .iter()
                .any(|q| q != *p && q.starts_with(&format!("{}/", p)))
        })
        .cloned()
        .collect())
}

/// 连续回退（已有回退态）：**只备份首次回退**；再次回退时回退期间的更改内容
/// （上次回退检出的中间态）需丢弃确认——discard=true 丢弃后继续，false 则报错
/// （GUI 弹窗「丢弃并跳转 / 留下」）；head_before 始终为首回退前。
pub fn rollback(
    project_root: &Path,
    revision: &str,
    hidden: &[String],
    discard: bool,
) -> Result<()> {
    let _guard = RollbackOpGuard::new();
    let existing = crate::timeline::read_marker(project_root)?;
    // 连续回退：head_before 沿用首次（恢复始终回到最初回退前）；只备份首次回退
    let head_before = match &existing {
        Some(m) => m.head_before.clone(),
        None => lore_backend::current_revision(project_root)?,
    };
    let first_backup = existing.is_none();
    let result = rollback_inner(
        project_root,
        revision,
        hidden,
        discard,
        &existing,
        &head_before,
    );
    if result.is_err() && first_backup {
        // 首次回退失败：把已备份的 dirty 还原回工作区（否则文件"消失"，
        // 下次回退 backup_dirty_to 清空备份目录会导致数据丢失）；
        // HEAD 可能已被 branch_reset 移动（后续检出步骤失败）→ 尽力还原回 head_before
        if let Err(e) = restore_backup_at(project_root, &rollback_backup_dir(project_root), &[]) {
            // 还原失败：备份目录仍在（restore 失败不删目录），保留即可重试
            eprintln!("[rb] {}", crate::i18n::tf("err.debug.rollbackRestoreFailed", &[("error", &e.to_string())]));
        }
        if let Ok(cur) = lore_backend::current_revision(project_root) {
            if cur != head_before {
                let _ = lore_backend::branch_reset(project_root, &head_before);
            }
        }
    }
    result
}

fn rollback_inner(
    project_root: &Path,
    revision: &str,
    hidden: &[String],
    discard: bool,
    existing: &Option<crate::timeline::RollbackMarker>,
    head_before: &str,
) -> Result<()> {
    let t_start = std::time::Instant::now();
    match existing {
        Some(_) => {
            // 连续回退：只有"真修改"（内容与检出不符）才需丢弃确认；纯检出自动丢弃不弹窗
            let t1 = std::time::Instant::now();
            let modified = rollback_modified_files(project_root)?;
            eprintln!("[rb-t] modified_files: {}ms", t1.elapsed().as_millis());
            if !discard && !modified.is_empty() {
                bail!(
                    "{}",
                    crate::i18n::coded(
                        "rollback_discard_confirm",
                        crate::i18n::t("err.rollback.discardConfirm"),
                    )
                );
            }
            discard_dirty(project_root, hidden)?;
        }
        None => {
            let t1 = std::time::Instant::now();
            let backup_dir = rollback_backup_dir(project_root);
            let _backup = backup_dirty_to(project_root, hidden, &backup_dir)?;
            eprintln!("[rb-t] backup_dirty: {}ms", t1.elapsed().as_millis());
        }
    }
    // 目标 = X 的父（X-1）；首条无父 → reset 到自身（工作区还原为该记录内容）
    let t2 = std::time::Instant::now();
    let parent = lore_backend::revision_parent(project_root, revision)?;
    eprintln!("[rb-t] revision_parent: {}ms", t2.elapsed().as_millis());
    let mut backfilled_init: Option<String> = None;
    let mut backfilled_files: Vec<String> = Vec::new();
    let rollback_point = match &parent {
        Some(p) => {
            let t3 = std::time::Instant::now();
            reset_loreignore_to(project_root, p)?;
            lore_backend::branch_reset(project_root, p)?;
            eprintln!("[rb-t] branch_reset: {}ms", t3.elapsed().as_millis());
            p.clone()
        }
        None => {
            // 旧项目首条记录无父（无 init 提交）：reset 自身后，把 HEAD 树（= 该记录）的用户文件
            // 从树中移除——物理删除（staged D）→ 提交空提交（kind=init，仅 .loreignore）→
            // 再从该记录写回 → 文件全部变 untracked（changes 区可重新勾选/修改）。
            // 任一步失败 → 还原（unstage + HEAD 还原，工作区完整恢复）——回退失败不丢文件。
            let t3 = std::time::Instant::now();
            reset_loreignore_to(project_root, revision)?;
            lore_backend::branch_reset(project_root, revision)?;
            let backfill = || -> Result<(Vec<String>, String)> {
                // 必须指定 --revision：不带时 dump 会受 `status --scan` 持久化的 untracked 标志
                // 污染（含已移出的文件），导致误删用户文件/写回失败
                let remove_paths = dump_tree_files(project_root, revision)?;
                // 物理删除：NotFound（磁盘已无此文件——用户改名/移动）视为已删（stage D 正常）；
                // 其他错误（占用/权限）→ 明确报错并还原（文件已删的写回 + unstage）
                let mut removed_ok: Vec<String> = Vec::new();
                for p in &remove_paths {
                    match std::fs::remove_file(project_root.join(p)) {
                        Ok(_) => removed_ok.push(p.clone()),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => {
                            for done in &removed_ok {
                                let _ = write_back(project_root, done, revision);
                            }
                            let _ = lore_backend::unstage_all(project_root);
                            bail!("{}", crate::i18n::tf("err.repo.deleteBusy", &[("path", p.as_str()), ("error", &e.to_string())]));
                        }
                    }
                }
                // stage 全部（含磁盘缺失的——D 状态；全部 remove 成功/缺失才走到这，无"未变更"路径）
                if !remove_paths.is_empty() {
                    if let Err(e) =
                        lore_backend::run_lore_paths(project_root, &["stage"], &remove_paths)
                    {
                        for done in &removed_ok {
                            let _ = write_back(project_root, done, revision);
                        }
                        let _ = lore_backend::unstage_all(project_root);
                        return Err(e);
                    }
                }
                let init_id = lore_backend::force_init_commit(project_root).map_err(|e| {
                    for done in &removed_ok {
                        let _ = write_back(project_root, done, revision);
                    }
                    let _ = lore_backend::unstage_all(project_root);
                    e
                })?;
                // 写回该记录的文件（untracked，内容 = 检出版，等价"检出"）；批量 reset 一次完成
                reset_files_to(project_root, revision, &remove_paths)?;
                Ok((remove_paths, init_id))
            };
            let (remove_paths, init_id) = match backfill() {
                Ok(v) => v,
                Err(e) => {
                    // 还原：unstage + HEAD 还原（branch reset 回 head_before → 工作区完整恢复）
                    let _ = lore_backend::unstage_all(project_root);
                    if let Ok(cur) = lore_backend::current_revision(project_root) {
                        if cur != head_before {
                            let _ = lore_backend::branch_reset(project_root, head_before);
                        }
                    }
                    return Err(e);
                }
            };
            backfilled_files = remove_paths;
            backfilled_init = Some(init_id.clone());
            eprintln!(
                "[rb-t] branch_reset(first)+init: {}ms",
                t3.elapsed().as_millis()
            );
            init_id
        }
    };
    // 检出文件 = X 相对 X-1 的 A/M 文件（“这条记录真正改了什么”）。
    // branch reset 已把工作区恢复到 X-1，因此：
    //   - 未改文件已经等于 X 的内容，不需要写回；
    //   - A/M 文件写回 X 版本；
    //   - D 文件由 deleted_files 标记并从工作区移除，使工作区精确等于 X。
    // 这样回退后变更区只显示本记录改动，不会把 X 整棵树里所有历史内容都列成“已检出”。
    let t4 = std::time::Instant::now();
    let changes = lore_backend::revision_changes(project_root, revision)?;
    eprintln!("[rb-t] revision_changes: {}ms", t4.elapsed().as_millis());
    let mut deleted_files: Vec<String> = Vec::new();
    for (status, path) in &changes {
        if *status == 'D' {
            deleted_files.push(path.clone());
        }
    }
    // 无父补 init 场景（None 分支）：change_files = 写回的文件列表（工作区 = 检出版）
    let change_files: Vec<String> = if backfilled_init.is_some() {
        backfilled_files.clone()
    } else {
        changes
            .iter()
            .filter(|(status, _)| *status != 'D')
            .map(|(_, p)| p.clone())
            .collect()
    };
    // 统一检出：批量 reset change_files 到所选版本 X——`file reset` 一次可传多个路径，
    // 比逐文件 `file write` spawn N 次 lore 快很多；忽略文件不在版本树中，不受影响。
    if !change_files.is_empty() {
        let t5 = std::time::Instant::now();
        reset_files_to(project_root, revision, &change_files)?;
        eprintln!("[rb-t] write_back: {}ms", t5.elapsed().as_millis());
    }
    // 工作区精确等于所选记录 X：把 X 相对其父删除的文件从工作区移除，
    // 避免“更早记录里的文件”残留到回退后的工作区。
    for p in &deleted_files {
        let _ = std::fs::remove_file(project_root.join(p));
    }
    // 检出后（工作区 = X 内容）记录每个 change_files 的 sha256，用于判定"真修改"（已检出 vs 已修改）
    let mut change_hashes: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for p in &change_files {
        if let Ok(h) = file_sha256(&project_root.join(p)) {
            change_hashes.insert(p.clone(), h);
        }
    }
    crate::timeline::write_marker(
        project_root,
        &crate::timeline::RollbackMarker {
            rollback_point,
            superseded_point: revision.to_string(),
            head_before: head_before.to_string(),
            deleted_files,
            change_files,
            change_hashes,
        },
    )?;
    eprintln!("[rb-t] total: {}ms", t_start.elapsed().as_millis());
    Ok(())
}

/// 文件内容 hash（DefaultHasher/SipHash，十六进制）。读不到（文件缺失/IO 错误）返回空串——
/// 与任何检出 hash 都不等 → 视为修改。
fn file_sha256(path: &Path) -> Result<String> {
    use std::hash::Hasher;
    use std::io::Read;
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return Ok(String::new()),
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return Ok(String::new()),
        };
        hasher.write(&buf[..n]);
    }
    Ok(format!("{:016x}", hasher.finish()))
}

/// 回退状态下的"真修改"文件（**连续回退丢弃确认**用；恢复确认用 [rollback_modified_for_restore]）：
/// - change_files 中工作区 hash ≠ 检出 hash 的（修改过检出内容）
/// - 不在 change_files 的普通未提交改动（用户编辑非检出文件）
/// - 回退期间用户新建的 untracked（真实工作；丢弃路径会把它移出工作区，必须确认——审查 P0-1）
/// 纯检出（内容与检出一致）不算修改。无回退态 → 空。
/// 旧 marker 无 change_hashes 时 fallback 全量 changed_files（保守：视为修改）。
pub fn rollback_modified_files(project_root: &Path) -> Result<Vec<String>> {
    rollback_modified_files_raw(project_root)
}

/// 恢复确认（undo_rollback）用的"真修改"：**只含跟踪文件**的修改。
/// 未跟踪新文件不进恢复确认列表——恢复不会删除它们（restore_backup 写回归还，
/// 有测试锁死"恢复不得删除用户新建的未跟踪文件"），列出只会误导用户以为会被丢弃。
pub fn rollback_modified_for_restore(project_root: &Path) -> Result<Vec<String>> {
    let marker = crate::timeline::read_marker(project_root)?.context(crate::i18n::t("err.repo.noRollbackState"))?;
    let hidden = crate::hidden::load_hidden(project_root);
    // 回退期间新建的 untracked（不在 change_files 内）= 恢复确认不关心（不会被删除）
    let untracked_new: std::collections::HashSet<String> = changed_files(project_root, &hidden)?
        .into_iter()
        .filter(|f| f.state == LoreState::Untracked && !marker.change_files.contains(&f.path))
        .map(|f| f.path)
        .collect();
    Ok(rollback_modified_files_raw(project_root)?
        .into_iter()
        .filter(|p| !untracked_new.contains(p))
        .collect())
}

/// "真修改"基础计算（两个包装共用；untracked 计入——由包装按用途过滤）。
fn rollback_modified_files_raw(project_root: &Path) -> Result<Vec<String>> {
    let Some(marker) = crate::timeline::read_marker(project_root)? else {
        return Ok(Vec::new());
    };
    let hidden = crate::hidden::load_hidden(project_root);
    // 目录行（`A refer/`）不算真修改——目录状态由 change_files 的文件覆盖（目录行会被误判）
    let all = changed_files(project_root, &hidden)?
        .into_iter()
        .filter(|f| !f.path.ends_with('/'))
        .collect::<Vec<_>>();
    if marker.change_hashes.is_empty() {
        return Ok(all
            .into_iter()
            .map(|f| f.path)
            .filter(|p| !marker.deleted_files.contains(p))
            .collect());
    }
    let mut out: Vec<String> = Vec::new();
    for p in &marker.change_files {
        let cur = file_sha256(&project_root.join(p))?;
        if marker.change_hashes.get(p).map(String::as_str) != Some(cur.as_str()) {
            out.push(p.clone());
        }
    }
    for f in all {
        if f.state == LoreState::Untracked {
            // 回退检出的新增（在 change_files 内）= 检出产物，丢弃无需确认；
            // 但回退期间用户新建的 untracked 是真实工作，必须计入"真修改"——
            // 否则连续回退的 discard_dirty 会在没有任何提示的情况下把它删掉（审查 P0-1）。
            if !marker.change_files.contains(&f.path) {
                out.push(f.path.clone());
            }
            continue;
        }
        // 回退删除文件（deleted_files）属于回退检出的一部分，不是用户“真修改”，不触发恢复确认
        if marker.deleted_files.contains(&f.path) {
            continue;
        }
        if !marker.change_files.contains(&f.path) {
            out.push(f.path);
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// 丢弃回退期间的未提交更改（连续回退确认后）：Modified/Deleted 还原到 HEAD，
/// untracked 移入 .keinestamp/discard-backup-*（用户已确认丢弃，但留一份可找回的副本）。
/// staged（Added）与首次回退的 backup_dirty_to 一致：bail（staged state 会阻止 branch reset，不物理删文件）。
fn discard_dirty(project_root: &Path, hidden: &[String]) -> Result<()> {
    let files = changed_files(project_root, hidden)?;
    let mut reset_paths: Vec<String> = Vec::new();
    // 丢弃的未跟踪内容不物理删除，移进可找回的丢弃备份（用户确认过"丢弃"，
    // 但这是唯一不依赖 revision 历史的副本，留一份成本极低）
    let discard_dir = project_root.join(crate::hidden::PRIVATE_DIR).join(format!(
        "discard-backup-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let mut discarded = 0usize;
    for f in &files {
        match f.state {
            LoreState::Modified | LoreState::Deleted => reset_paths.push(f.path.clone()),
            LoreState::Untracked => {
                let src = project_root.join(&f.path);
                if !src.is_file() {
                    continue;
                }
                let dst = discard_dir.join(&f.path);
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::copy(&src, &dst)?;
                std::fs::remove_file(&src)?;
                discarded += 1;
            }
            LoreState::Added => bail!("{}", crate::i18n::t("err.repo.stagedDirty")),
            _ => {}
        }
    }
    if !reset_paths.is_empty() {
        lore_backend::run_lore_paths(project_root, &["file", "reset"], &reset_paths)?;
    }
    if discarded > 0 {
        eprintln!("[rb] {}", crate::i18n::tf("err.debug.discardedUntracked", &[("dir", &discard_dir.display().to_string()), ("count", &discarded.to_string())]));
        prune_discard_backups(project_root, 5);
    }
    Ok(())
}

/// 丢弃备份只保留最近 N 份，避免反复回退把磁盘塞满。
fn prune_discard_backups(project_root: &Path, keep: usize) {
    prune_prefixed_dirs(project_root, "discard-backup-", keep);
    // 归档下来的"未消费旧备份"同样限量（正常情况下不会有，只有失败重试才产生）
    prune_prefixed_dirs(project_root, "rollback-backup-prev-", 3);
}

fn prune_prefixed_dirs(project_root: &Path, prefix: &str, keep: usize) {
    let private = project_root.join(crate::hidden::PRIVATE_DIR);
    let Ok(rd) = std::fs::read_dir(&private) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    // 目录名带纳秒时间戳 → 字典序即时间序
    dirs.sort();
    if dirs.len() <= keep {
        return;
    }
    for old in &dirs[..dirs.len() - keep] {
        let _ = std::fs::remove_dir_all(old);
    }
}

/// 取消单个文件的更改（git restore 语义）：`lore file reset <path>` 还原到 HEAD——
/// M（已修改）覆盖回最近记录版本 / D（已删除）从 HEAD 恢复。
/// 仅工作区改动（前端菜单按状态码 M/D 控制；staged/untracked 不在此范围）。
pub fn discard_file_changes(project_root: &Path, path: &str) -> Result<()> {
    if path.is_empty() || path.ends_with('/') {
        bail!("{}", crate::i18n::t("err.repo.invalidPath"));
    }
    let full = project_root.join(path);
    if let Some(parent) = full.parent() {
        // file reset 不创建父目录（实测 os error 2）——D 恢复嵌套路径时须先建
        std::fs::create_dir_all(parent)?;
    }
    lore_backend::run_lore(project_root, &["file", "reset", path])?;
    Ok(())
}

/// branch reset 前把 `.loreignore` 还原到目标树版本：它是自动记录文件（hidden 过滤看不到
/// dirty），但 lore 的 reset 校验其内容（工作区 vs 目标树不等会拒绝）。目标树必有该文件
/// （每次记录自动 stage 提交）→ `file reset --revision <目标>` 精确还原（实测无需 --force）。
fn reset_loreignore_to(project_root: &Path, target: &str) -> Result<()> {
    lore_backend::run_lore(
        project_root,
        &[
            "file",
            "reset",
            "--revision",
            target,
            crate::hidden::LOREIGNORE,
        ],
    )?;
    Ok(())
}

/// 回退冲突检测：**真修改**（用户回退后改过的内容，排除纯检出）∩ 回退前暂存内容
/// （同名文件两边都有用户内容）。纯检出 + 回退前 dirty → 无冲突（恢复直接执行：
/// 检出默认丢弃、回退前暂存自动取回）。
fn rollback_conflicts_with_modified(
    project_root: &Path,
    modified: &std::collections::HashSet<String>,
) -> Result<Vec<String>> {
    let stashed: std::collections::HashSet<String> =
        stashed_files(project_root)?.into_iter().collect();
    let mut conflicts: Vec<String> = modified.intersection(&stashed).cloned().collect();
    conflicts.sort();
    Ok(conflicts)
}

pub fn rollback_conflicts(project_root: &Path) -> Result<Vec<String>> {
    let _marker = crate::timeline::read_marker(project_root)?.context(crate::i18n::t("err.repo.noRollbackState"))?;
    let modified: std::collections::HashSet<String> =
        rollback_modified_files(project_root)?.into_iter().collect();
    rollback_conflicts_with_modified(project_root, &modified)
}

/// 撤销回退（恢复）：无冲突时自动带回（回退前暂存取回；检出文件丢弃，用户新编辑带回）。
/// 有冲突时返回错误（前端走 rollback_conflicts + resolve_rollback_conflicts）。
/// 恢复确认：changes 区有"已修改/删除"内容（非纯检出）时——
/// confirm=None（未确认）→ 报错；Some(true) = 丢弃（修改与回退删除内容不取回）；
/// Some(false) = 留下（已修改的检出取回，删除标记文件保留）。纯检出时 confirm 忽略直接执行。
pub fn undo_rollback(project_root: &Path, hidden: &[String], confirm: Option<bool>) -> Result<()> {
    let _guard = RollbackOpGuard::new();
    // 两个列表用途不同：
    // - 冲突检测用完整列表（stashed 备份里含 untracked，交集冲突语义不变）
    // - 确认判定用 rollback_modified_for_restore（只含跟踪文件修改）——未跟踪新文件
    //   恢复时不会被删除（写回归还），不应要求确认或进确认列表
    let modified = rollback_modified_files(project_root)?;
    let confirm_modified = rollback_modified_for_restore(project_root)?;
    let modified_set: std::collections::HashSet<String> =
        modified.iter().cloned().collect();
    let conflicts = rollback_conflicts_with_modified(project_root, &modified_set)?;
    if !conflicts.is_empty() {
        eprintln!("[restore] {}", crate::i18n::tf("err.debug.conflicts", &[("files", &format!("{:?}", conflicts))]));
        let files = conflicts.join(", ");
        bail!(
            "{}",
            crate::i18n::coded(
                "rollback_conflict",
                crate::i18n::tf("err.rollback.conflict", &[("files", files.as_str())]),
            )
        );
    }
    let marker = crate::timeline::read_marker(project_root)?.context(crate::i18n::t("err.repo.noRollbackState"))?;
    // 确认判定只看"真修改"（用户改过/删过内容）；回退删除标记（deleted_files）属检出
    // 的一部分（恢复时由 branch_reset 自动处理）→ 不触发确认
    if !confirm_modified.is_empty() && confirm.is_none() {
        let files = confirm_modified.join(", ");
        bail!(
            "{}",
            crate::i18n::coded(
                "restore_confirm",
                crate::i18n::tf("err.rollback.restoreConfirm", &[("files", files.as_str())]),
            )
        );
    }
    eprintln!(
        "[restore] rollback_point={} head_before={} change_files={:?}",
        &marker.rollback_point[..7.min(marker.rollback_point.len())],
        &marker.head_before[..7.min(marker.head_before.len())],
        marker.change_files
    );
    // 检出文件默认丢弃（恢复 = 回到回退前状态）；确认"留下"时已修改的检出取回
    let mut exclude_new = marker.change_files.clone();
    if confirm == Some(true) {
        for p in &marker.deleted_files {
            if !exclude_new.contains(p) {
                exclude_new.push(p.clone());
            }
        }
    } else {
        exclude_new.retain(|p| !modified.contains(p));
    }
    let rollback_point = marker.rollback_point.clone();
    let result = finish_rollback_restore(project_root, hidden, &exclude_new);
    if result.is_err() {
        // 恢复失败：HEAD 可能已被 branch_reset 移动（后续取回步骤失败）→ 尽力还原回回退点
        // （marker 保留，避免"恢复按钮 disabled + 状态不一致"卡死）
        if let Ok(cur) = lore_backend::current_revision(project_root) {
            if cur != rollback_point {
                let _ = lore_backend::branch_reset(project_root, &rollback_point);
                let _ =
                    restore_backup_at(project_root, &rollback_backup_new_dir(project_root), &[]);
            }
        }
    }
    result?;
    eprintln!("[restore] 完成");
    Ok(())
}

/// 冲突解决后恢复：choices = [(path, "current"|"stashed")]——"current"=当前版本改动，保留回退期间内容；
/// "stashed"=回退前改动，用回退前暂存内容。
pub fn resolve_rollback_conflicts(
    project_root: &Path,
    hidden: &[String],
    choices: &[(String, String)],
) -> Result<()> {
    let _guard = RollbackOpGuard::new();
    let marker = crate::timeline::read_marker(project_root)?.context(crate::i18n::t("err.repo.noRollbackState"))?;
    // 选择"current"的冲突文件：检出内容带回（不排除）；其余检出文件默认丢弃
    let keep_current: std::collections::HashSet<&str> = choices
        .iter()
        .filter(|(_, c)| c == "current")
        .map(|(p, _)| p.as_str())
        .collect();
    let mut exclude_new: Vec<String> = marker
        .change_files
        .iter()
        .filter(|p| !keep_current.contains(p.as_str()))
        .cloned()
        .collect();
    exclude_new.extend(
        choices
            .iter()
            .filter(|(_, c)| c == "stashed")
            .map(|(p, _)| p.clone()),
    );
    finish_rollback_restore(project_root, hidden, &exclude_new)?;
    Ok(())
}

/// 恢复执行：当前改动暂存 → reset head_before → 恢复回退前暂存 + 回退期间改动（exclude_new 跳过）。
/// 检出文件（change_files）默认丢弃（不带回）——回退语义：恢复 = 回到回退前状态。
fn finish_rollback_restore(
    project_root: &Path,
    hidden: &[String],
    exclude_new: &[String],
) -> Result<()> {
    let marker = crate::timeline::read_marker(project_root)?.context(crate::i18n::t("err.repo.noRollbackState"))?;
    let current = lore_backend::current_revision(project_root)?;
    if current != marker.rollback_point {
        bail!("{}", crate::i18n::t("err.repo.newRecordAfterRollback"));
    }
    let new_dir = rollback_backup_new_dir(project_root);
    // 只 scan 一次：备份当前改动 + 后续丢弃 untracked 检出新增文件共用同一份 changed_files
    let changed = changed_files(project_root, hidden)?;
    let new_backup = backup_dirty_to_with_files(project_root, hidden, &new_dir, &changed)?;
    eprintln!("[restore] new_backup={}", new_backup);
    // 检出新增文件（HEAD 树无 → untracked，backup_dirty_to 不处理）会阻止 branch reset
    // （lore 对 untracked 有本地内容也拒绝同步）→ 丢弃 = 物理删除（仅 change_files 内的检出新增）
    for f in &changed {
        if f.state == LoreState::Untracked && marker.change_files.contains(&f.path) {
            eprintln!("[restore] {}", crate::i18n::tf("err.debug.discardedNewFiles", &[("path", &f.path)]));
            let _ = std::fs::remove_file(project_root.join(&f.path));
        }
    }
    let t_reset = std::time::Instant::now();
    reset_loreignore_to(project_root, &marker.head_before)?;
    lore_backend::branch_reset(project_root, &marker.head_before)?;
    eprintln!(
        "[restore] branch_reset: {}ms",
        t_reset.elapsed().as_millis()
    );
    // 统一写回：branch reset 不处理忽略文件（残留回退点内容）→ 丢弃项（exclude_new）中
    // head_before 树含的文件从 head_before 写回覆盖（含忽略文件）；head_before 树无的
    // （检出新增）已在上方物理删除；留下项（exclude_new 不含）保留用户内容
    let exclude_set: std::collections::HashSet<&str> =
        exclude_new.iter().map(String::as_str).collect();
    let head_files: std::collections::HashSet<String> =
        dump_tree_files(project_root, &marker.head_before)?
            .into_iter()
            .collect();
    let mut reset_paths: Vec<String> = Vec::new();
    for p in &marker.change_files {
        if head_files.contains(p) && exclude_set.contains(p.as_str()) {
            reset_paths.push(p.clone());
        }
    }
    if !reset_paths.is_empty() {
        let t_write = std::time::Instant::now();
        // 写回失败必须中止：继续走下去会清 marker + 删备份，工作区停在半状态且无法重试
        if let Err(e) = reset_files_to(project_root, &marker.head_before, &reset_paths) {
            bail!("{}", crate::i18n::tf("err.repo.restoreWriteFailed", &[("count", &reset_paths.len().to_string()), ("error", &e.to_string())]));
        }
        eprintln!(
            "[restore] write_back: {}ms ({} files)",
            t_write.elapsed().as_millis(),
            reset_paths.len()
        );
    }
    // 先恢复回退前暂存（全部），再恢复回退期间改动（后写优先；exclude_new = 丢弃项）
    let backup_dir = rollback_backup_dir(project_root);
    // 还原失败必须向上传播：这是用户回退前未提交改动的唯一副本，
    // 吞错后继续 remove_dir_all 就是永久数据丢失（审查 P0-2）
    restore_backup_at(project_root, &backup_dir, &[])
        .context(crate::i18n::t("err.repo.restoreStashFailed"))?;
    if new_backup {
        restore_backup_at(project_root, &new_dir, exclude_new)
            .context(crate::i18n::t("err.repo.restoreChangesFailed"))?;
    }
    let _ = std::fs::remove_dir_all(&backup_dir);
    let _ = std::fs::remove_dir_all(&new_dir);
    crate::timeline::clear_rollback(project_root)?;
    Ok(())
}

/// 回退暂存目录（仓库内 .keinestamp/，应用层隐藏、跨会话持久）
fn rollback_backup_dir(project_root: &Path) -> PathBuf {
    project_root
        .join(crate::hidden::PRIVATE_DIR)
        .join("rollback-backup")
}

fn rollback_backup_new_dir(project_root: &Path) -> PathBuf {
    project_root
        .join(crate::hidden::PRIVATE_DIR)
        .join("rollback-backup-new")
}

/// 回退态直接提交（顶替）时，把回退前暂存的未追踪内容合并回工作区。
/// 不覆盖已存在的文件：如果新提交已经产生了同名文件，保留新文件。
fn restore_untracked_from_backup(project_root: &Path) -> Result<()> {
    let dir = rollback_backup_dir(project_root);
    if !dir.exists() {
        return Ok(());
    }
    let meta_path = dir.join("backup-meta.json");
    let Ok(content) = std::fs::read_to_string(&meta_path) else {
        return Ok(());
    };
    let Ok(meta) = serde_json::from_str::<serde_json::Value>(&content) else {
        return Ok(());
    };
    let Some(untracked) = meta.get("untracked").and_then(|v| v.as_array()) else {
        return Ok(());
    };
    for p in untracked.iter().filter_map(|v| v.as_str()) {
        let src = dir.join(p);
        if !src.is_file() {
            continue;
        }
        let dst = project_root.join(p);
        if dst.exists() {
            // 新提交已产生同名文件时不覆盖，避免丢掉新版本内容
            continue;
        }
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&src, &dst)?;
    }
    Ok(())
}

/// 清回退标记 + 暂存备份（顶替记录后保留未追踪内容，放弃其余暂存内容）
pub fn clear_rollback(project_root: &Path) -> Result<()> {
    // 回退态提交是用户确认过的顶替操作：把之前移出的未追踪内容合并回工作区。
    // 合并失败时**保留备份目录**（宁可留垃圾也不丢唯一副本），下次回退/恢复会处理。
    let merge_failed = match restore_untracked_from_backup(project_root) {
        Ok(()) => false,
        Err(e) => {
            eprintln!("[rb] {}", crate::i18n::tf("err.repo.untrackedMergeFailed", &[("dir", &rollback_backup_dir(project_root).display().to_string()), ("error", &e.to_string())]));
            true
        }
    };
    if !merge_failed {
        let _ = std::fs::remove_dir_all(rollback_backup_dir(project_root));
    }
    let _ = std::fs::remove_dir_all(rollback_backup_new_dir(project_root));
    crate::timeline::clear_rollback(project_root)
}

/// 回退状态下记录 = 顶替（branch reset 后正常 commit，父=回退点），成功后清除回退标记。
pub fn record_after_rollback(
    project_root: &Path,
    message: &str,
    tag: Option<&str>,
    hidden: &[String],
) -> Result<String> {
    let rev = record(project_root, message, tag, None, hidden)?;
    crate::lore_project::clear_rollback(project_root)?;
    Ok(rev)
}

/// web 产物版本号（部署版本 hint）：`.keinestamp/web-version` 本地计数器（产物重建时自增）。
/// `.keinestamp/` 整体隔离后 web 不进 lore 仓库，版本不再来自 kind=web 历史计数。
pub fn web_revision_count(project_root: &Path) -> Result<u64> {
    let path = project_root
        .join(crate::hidden::PRIVATE_DIR)
        .join("web-version");
    let Ok(content) = std::fs::read_to_string(&path) else {
        return Ok(0);
    };
    Ok(content.trim().parse::<u64>().unwrap_or(0))
}

/// web 产物重建后自增版本号（原子写：temp + rename）。
pub fn bump_web_version(project_root: &Path) -> Result<u64> {
    let next = web_revision_count(project_root)? + 1;
    let dir = project_root.join(crate::hidden::PRIVATE_DIR);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("web-version");
    let tmp = dir.join(format!("web-version.tmp{}", std::process::id()));
    std::fs::write(&tmp, next.to_string())?;
    std::fs::rename(&tmp, &path)?;
    Ok(next)
}

/// 导出 entry 全部文件到指定目录（dump 解析 + 逐文件导出）
pub fn export_entry(project_root: &Path, revision: &str, dest: &Path) -> Result<()> {
    lore_backend::export_files(project_root, revision, dest)
}

/// 备份未提交改动到指定目录（暂存语义，v1 stash）：
/// - Modified tracked 文件：复制到备份目录（保留相对路径）→ `file reset` 还原到 HEAD
/// - Deleted tracked 文件：记清单（写入 `backup-meta.json` 持久化，供跨进程恢复）→ `file reset` 恢复
/// - untracked 文件：**不移动**，保留在工作区（实测 Lore branch reset 可正常保留 untracked）
/// 返回是否产生了备份（无改动 → false）。
fn backup_dirty_to(project_root: &Path, hidden: &[String], dir: &Path) -> Result<bool> {
    let files = changed_files(project_root, hidden)?;
    backup_dirty_to_with_files(project_root, hidden, dir, &files)
}

fn backup_dirty_to_with_files(
    project_root: &Path,
    _hidden: &[String],
    dir: &Path,
    files: &[LoreStatusLine],
) -> Result<bool> {
    let mut reset_paths: Vec<String> = Vec::new();
    let mut deleted = Vec::new();
    let mut backup_files = Vec::new();
    let mut untracked = Vec::new();
    for f in files {
        match f.state {
            LoreState::Modified => {
                backup_files.push(f.path.clone());
                reset_paths.push(f.path.clone());
            }
            LoreState::Deleted => {
                deleted.push(f.path.clone());
                reset_paths.push(f.path.clone());
            }
            // 未跟踪内容必须移出工作区并备份：它们不在任何 revision 树里，
            // 一旦后续连续回退走到 discard_dirty 就再也找不回来（2026-10 审查 P0-1）。
            LoreState::Untracked => untracked.push(f.path.clone()),
            LoreState::Added => bail!("{}", crate::i18n::t("err.repo.stagedDirty")),
            _ => {}
        }
    }
    if reset_paths.is_empty() && untracked.is_empty() {
        return Ok(false);
    }
    // 目录已存在 = 上一次回退/恢复留下但尚未消费的备份（可能正是唯一一份副本）。
    // 直接 remove_dir_all 会把它删掉——改成挪到旁边保留（2026-10 复核 P0）。
    if dir.exists() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let aside = dir.with_file_name(format!("rollback-backup-prev-{stamp}"));
        std::fs::rename(dir, &aside).with_context(|| crate::i18n::tf("err.repo.backupArchiveFailed", &[("path", &dir.display().to_string())]))?;
        eprintln!("[rb] 旧的未消费备份已归档到 {}", aside.display());
    }
    for p in &backup_files {
        let src = project_root.join(p);
        if src.is_file() {
            let dst = dir.join(p);
            if let Some(parent) = dst.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&src, &dst)?;
        }
    }
    // 未跟踪：先复制进备份目录，再移出工作区（Lore branch reset 不接受带本地内容的 untracked）。
    // 复制成功但删除失败时仍然保留副本，调用方按失败处理更安全。
    for p in &untracked {
        let src = project_root.join(p);
        if !src.is_file() {
            continue;
        }
        let dst = dir.join(p);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&src, &dst)?;
        std::fs::remove_file(&src).with_context(|| crate::i18n::tf("err.repo.untrackedBusy", &[("path", p.as_str())]))?;
    }
    if !deleted.is_empty() || !untracked.is_empty() {
        // 仅删除/仅未跟踪时目录可能尚未创建
        std::fs::create_dir_all(dir)?;
        let meta = serde_json::json!({ "deleted": deleted, "untracked": untracked });
        std::fs::write(
            dir.join("backup-meta.json"),
            serde_json::to_string_pretty(&meta)?,
        )?;
    }
    if !reset_paths.is_empty() {
        lore_backend::run_lore_paths(project_root, &["file", "reset"], &reset_paths)?;
    }
    Ok(true)
}

/// 恢复暂存内容到工作区（目录存在且有备份时）；恢复后删除备份目录。
/// exclude：恢复时跳过的相对路径（冲突解决中"选择回退前版本"的文件）。
fn restore_backup_at(project_root: &Path, dir: &Path, exclude: &[String]) -> Result<bool> {
    if !dir.exists() {
        return Ok(false);
    }
    let mut deleted: Vec<String> = Vec::new();
    let meta_path = dir.join("backup-meta.json");
    if let Ok(content) = std::fs::read_to_string(&meta_path) {
        if let Ok(meta) = serde_json::from_str::<serde_json::Value>(&content) {
            if let Some(arr) = meta.get("deleted").and_then(|d| d.as_array()) {
                deleted = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect();
            }
        }
    }
    // 先复制再删 meta：复制失败时 meta 必须还在，否则重试会丢掉"已删除文件"清单
    copy_tree_excl(dir, project_root, exclude)?;
    let _ = std::fs::remove_file(&meta_path);
    // 删除清单同样遵守 exclude（冲突解决选"回退前改动"的文件不执行删除）
    for p in &deleted {
        if exclude.iter().any(|e| e == p) {
            continue;
        }
        let _ = std::fs::remove_file(project_root.join(p));
    }
    let _ = std::fs::remove_dir_all(dir);
    Ok(true)
}

fn copy_tree_excl(src: &Path, dst: &Path, exclude: &[String]) -> Result<()> {
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let rel = from
            .strip_prefix(src)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if exclude.iter().any(|e| e == &rel) {
            continue;
        }
        // 备份目录里的元数据文件不是用户内容：复制到工作区会变成"凭空多出来的文件"，
        // 下一次 record 还会把它提交进历史（2026-10 复核发现的回归）
        if rel == "backup-meta.json" {
            continue;
        }
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            std::fs::create_dir_all(&to)?;
            copy_tree_excl(&from, &to, exclude)?;
        } else {
            if let Some(p) = to.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// 回退前暂存的文件相对路径列表（不含 backup-meta.json）
fn stashed_files(project_root: &Path) -> Result<Vec<String>> {
    let dir = rollback_backup_dir(project_root);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    walk_relative(&dir, "", &mut out)?;
    out.retain(|p| p != "backup-meta.json");
    Ok(out)
}

fn walk_relative(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", prefix, name)
        };
        if entry.file_type()?.is_dir() {
            walk_relative(&entry.path(), &rel, out)?;
        } else {
            out.push(rel);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lore_backend::{self, create_repo, revision_history};
    use std::path::PathBuf;

    fn tmp_root(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("keinestamp_lp_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_changed_files_filters_hidden() {
        let root = tmp_root("cf");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "1").unwrap();
        std::fs::create_dir_all(root.join(".keinestamp").join("web")).unwrap();
        std::fs::write(root.join(".keinestamp/web/b.txt"), "2").unwrap();
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(files.iter().all(|f| !f.path.starts_with(".keinestamp/")));
        assert!(files.iter().any(|f| f.path == "a.txt"));
    }

    #[test]
    fn test_changed_files_ignores_untracked_deletion() {
        let root = tmp_root("cfuntrackeddel");
        create_repo(&root).unwrap();
        // 未提交文件：创建后直接删除，不应出现在变更列表（更不应标为“已删除”）
        std::fs::write(root.join("never_committed.txt"), "x").unwrap();
        std::fs::remove_file(root.join("never_committed.txt")).unwrap();
        // 未提交目录整体删除：Lore 可能报 D 目录行，但 changed_files 应过滤目录行/非 HEAD 树路径
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.txt"), "x").unwrap();
        std::fs::remove_dir_all(root.join("sub")).unwrap();

        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            !files.iter().any(|f| f.state == LoreState::Deleted),
            "未跟踪内容的删除不应标记为已删除: {:?}",
            files
                .iter()
                .map(|f| (&f.path, &f.state))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_changed_files_filters_dir_lines() {
        // lore 把目录作为一等条目：空目录/未跟踪目录会输出目录行（`A out/`）→ 变更面板
        // 会出现"幻影文件" → changed_files 必须过滤目录行（文件行足以呈现树节点）
        let root = tmp_root("cfdir");
        create_repo(&root).unwrap();
        // 空目录（lore status 报 `A out/`）
        std::fs::create_dir_all(root.join("out")).unwrap();
        // 未跟踪目录含文件（lore status 报 `A models/` + `A models/x.blend`）
        std::fs::create_dir_all(root.join("models")).unwrap();
        std::fs::write(root.join("models/x.blend"), "1").unwrap();
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            files.iter().all(|f| !f.path.ends_with('/')),
            "目录行应被过滤: {:?}",
            files.iter().map(|f| &f.path).collect::<Vec<_>>()
        );
        assert!(
            files.iter().any(|f| f.path == "models/x.blend"),
            "目录下文件行应保留"
        );
    }

    #[test]
    fn test_discard_file_changes_modified_and_deleted() {
        // 取消更改（git restore 语义）：M 覆盖回最新 HEAD / D 从 HEAD 恢复；目录行/空路径拒绝
        let root = tmp_root("discard");
        create_repo(&root).unwrap();
        let hidden = vec![".keinestamp/".to_string()];
        // 两次提交：HEAD 是第二版，reset 应还原到最新 HEAD
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        lore_backend::commit_files(&root, "c1", &[], &["a.txt".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        lore_backend::commit_files(&root, "c2", &[], &["a.txt".to_string()]).unwrap();
        // M：修改后取消 → 内容还原到 v2 + status 干净
        std::fs::write(root.join("a.txt"), "v3-modified").unwrap();
        discard_file_changes(&root, "a.txt").unwrap();
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v2");
        assert!(
            changed_files(&root, &hidden)
                .unwrap()
                .iter()
                .all(|f| f.path != "a.txt")
        );
        // D：删除后取消 → 恢复
        std::fs::remove_file(root.join("a.txt")).unwrap();
        discard_file_changes(&root, "a.txt").unwrap();
        assert!(root.join("a.txt").exists());
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v2");
        // 嵌套路径 + 空格/中文文件名（覆盖用户项目 `refer/ChatGPT Image ....png` 特征）
        let space_name = "refer/ChatGPT Image 2026年7月29日 03_28_37.png";
        let nested = root.join(space_name);
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "img1").unwrap();
        lore_backend::commit_files(&root, "c3", &[], &[space_name.to_string()]).unwrap();
        std::fs::write(&nested, "img2-modified").unwrap();
        discard_file_changes(&root, space_name).unwrap();
        assert_eq!(std::fs::read_to_string(&nested).unwrap(), "img1");
        // D + 父目录也删了：file reset 不建父目录 → create_dir_all 兜底恢复
        std::fs::remove_file(&nested).unwrap();
        std::fs::remove_dir_all(nested.parent().unwrap()).unwrap();
        discard_file_changes(&root, space_name).unwrap();
        assert_eq!(std::fs::read_to_string(&nested).unwrap(), "img1");
        // 防御：目录行/空路径拒绝
        assert!(discard_file_changes(&root, "out/").is_err());
        assert!(discard_file_changes(&root, "").is_err());
    }

    #[test]
    fn test_record_commits_and_kind_metadata() {
        let root = tmp_root("rec");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        record(&root, "msg", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        let hist = revision_history(&root).unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!(
            hist[0].metadata.get("kind").map(String::as_str),
            Some("user")
        );
        assert!(root.join(".keinestamp/web/timeline.json").exists());
    }

    #[test]
    fn test_empty_record_creates_private_marker_and_hides_from_timeline() {
        let root = tmp_root("emptyrec");
        create_repo(&root).unwrap();
        // 无任何用户改动 → 空提交 / 纯里程碑记录
        let hash = record(
            &root,
            "milestone only",
            None,
            None,
            &vec![".keinestamp/".to_string()],
        )
        .unwrap();
        let hist = revision_history(&root).unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].message, "milestone only");
        assert!(root.join(".keinestamp/milestone-marker").exists());
        let tl =
            crate::timeline::read_timeline(&crate::timeline::timeline_cache_path(&root)).unwrap();
        assert!(
            tl.entries[0]
                .files
                .iter()
                .all(|f| !f.starts_with(".keinestamp/") && f != ".loreignore"),
            "私有 marker 不应出现在时间线文件列表: {:?}",
            tl.entries[0].files
        );
        // 再次空提交也应成功（marker 内容每次变化，Lore 有可提交改动）
        let hash2 = record(
            &root,
            "another",
            None,
            None,
            &vec![".keinestamp/".to_string()],
        )
        .unwrap();
        assert_ne!(hash, hash2);
        let tl2 =
            crate::timeline::read_timeline(&crate::timeline::timeline_cache_path(&root)).unwrap();
        assert_eq!(tl2.entries.len(), 2);
        assert!(
            tl2.entries
                .iter()
                .all(|e| e.files.iter().all(|f| !f.starts_with(".keinestamp/"))),
            "所有空记录的文件列表都应隐藏私有 marker"
        );
    }

    #[test]
    fn test_record_auto_carries_loreignore() {
        let root = tmp_root("recig");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        std::fs::write(root.join(".loreignore"), ".keinestamp/.keinestamp.toml\n").unwrap();
        record(&root, "msg", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // .loreignore 应随记录自动入库（UI 隐藏但自动记录）
        let hist = revision_history(&root).unwrap();
        assert_eq!(hist.len(), 1);
        let out = lore_backend::run_lore(
            &root,
            &[
                "file",
                "write",
                "--path",
                ".loreignore",
                "--revision",
                &hist[0].id,
                "--output",
                &std::env::temp_dir()
                    .join("keinestamp_ig_check.txt")
                    .to_string_lossy(),
            ],
        )
        .unwrap();
        let _ = out;
        let saved =
            std::fs::read_to_string(std::env::temp_dir().join("keinestamp_ig_check.txt")).unwrap();
        assert!(
            saved.contains(".keinestamp/.keinestamp.toml"),
            ".loreignore 应被自动提交: {}",
            saved
        );
        let _ = std::fs::remove_file(std::env::temp_dir().join("keinestamp_ig_check.txt"));
        // 无 .loreignore 文件时 record 也应正常（不强制创建）
        let root2 = tmp_root("recig2");
        create_repo(&root2).unwrap();
        std::fs::write(root2.join("a.txt"), "y").unwrap();
        record(
            &root2,
            "msg2",
            None,
            None,
            &vec![".keinestamp/".to_string()],
        )
        .unwrap();
        let hist2 = revision_history(&root2).unwrap();
        assert_eq!(hist2.len(), 1);
    }

    #[test]
    fn test_record_with_tag_writes_metadata() {
        let root = tmp_root("rectag");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        record(
            &root,
            "msg",
            Some("建模"),
            None,
            &vec![".keinestamp/".to_string()],
        )
        .unwrap();
        let hist = revision_history(&root).unwrap();
        assert_eq!(
            hist[0].metadata.get("tag").map(String::as_str),
            Some("建模")
        );
        // timeline 缓存也应带 tag
        let timeline =
            crate::timeline::read_timeline(&crate::timeline::timeline_cache_path(&root)).unwrap();
        assert_eq!(timeline.entries[0].tag.as_deref(), Some("建模"));
    }

    #[test]
    fn test_record_custom_tag_added_to_project_flow() {
        let root = tmp_root("rectagflow");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        // 固定项目级配置，避免测试依赖本机全局默认配置
        crate::tag_groups::save_tag_groups(&root, &crate::tag_groups::default_tag_groups()).unwrap();
        let custom = vec!["手绘".to_string()];
        let hidden = vec![".keinestamp/".to_string()];
        record_with_category(
            &root,
            "msg",
            Some("手绘"),
            Some("blender"),
            Some(&custom),
            None,
            &hidden,
        )
        .unwrap();
        // 自定义标签进入当前项目对应流程
        let groups = crate::tag_groups::load_tag_groups(&root).unwrap();
        assert!(
            groups[0].tags.iter().any(|t| t == "手绘"),
            "自定义标签应补进项目级流程标签: {:?}",
            groups[0].tags
        );
        // 默认预设不变
        assert!(crate::tag_groups::default_tag_groups()[0]
            .tags
            .iter()
            .all(|t| t != "手绘"));
    }

    #[test]
    fn test_web_version_local_counter() {
        // .keinestamp/ 隔离后 web 版本 = 本地计数器（bump 自增，读回一致）
        let root = tmp_root("webcnt");
        create_repo(&root).unwrap();
        assert_eq!(web_revision_count(&root).unwrap(), 0);
        assert_eq!(bump_web_version(&root).unwrap(), 1);
        assert_eq!(bump_web_version(&root).unwrap(), 2);
        assert_eq!(web_revision_count(&root).unwrap(), 2);
    }

    #[test]
    fn test_rollback_undo_supersede_flow() {
        let root = tmp_root("rb");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        let r3 = record(&root, "r3", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 选 r3 回退 → 回退到 r2（r3 的父），r3 的改动（a.txt v3）作为未提交修改
        rollback(&root, &r3, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v3",
            "工作区 = r3 内容（未提交）"
        );
        assert!(rollback_state(&root).unwrap().active);

        // 撤销回退（回到 v3 的提交状态 HEAD=r3）
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert!(!rollback_state(&root).unwrap().active);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v3");
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r3,
            "HEAD 恢复为 r3"
        );

        // 再选 r2 回退 → 回退到 r1，r2 改动未提交 → 修改后记录顶替
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        std::fs::write(root.join("a.txt"), "v4-supersede").unwrap();
        let r4 =
            record_after_rollback(&root, "r4", None, &vec![".keinestamp/".to_string()]).unwrap();
        assert_ne!(r4, r3);
        let hist = lore_backend::revision_history(&root).unwrap();
        assert_eq!(hist[0].message, "r4"); // 最新 revision 是 r4（r2/r3 被顶替出主线）
        assert!(!rollback_state(&root).unwrap().active);
        let _ = r1;
    }

    #[test]
    fn test_rollback_stashes_dirty_and_undo_restores() {
        let root = tmp_root("rbdirty");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        std::fs::write(root.join("b.txt"), "b1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // dirty: b.txt 改动（r2 未改 b.txt，与检出文件 a.txt 不冲突）+ untracked 新文件
        std::fs::write(root.join("b.txt"), "B-DIRTY").unwrap();
        std::fs::write(root.join("new.txt"), "n").unwrap();
        // 选 r2 回退 → 回退到 r1，r2 改动（a.txt v2）检出为未提交；
        // 回退前 dirty（b.txt B-DIRTY）暂存移出工作区
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v2",
            "工作区 = r2 检出内容"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "b1",
            "回退前 dirty 暂存移出（工作区 = r1 的 b.txt）"
        );
        assert!(
            !root.join("new.txt").exists(),
            "untracked 必须移出工作区（否则连续回退会静默丢失——审查 P0-1）"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".keinestamp/rollback-backup/new.txt")).unwrap(),
            "n",
            "untracked 内容原样进备份"
        );
        assert!(rollback_state(&root).unwrap().active);
        // 撤销回退：HEAD 回 r2 + 暂存 dirty 取回（无冲突自动带回）
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "B-DIRTY",
            "暂存 dirty 取回"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("new.txt")).unwrap(),
            "n",
            "untracked 文件仍保留"
        );
        assert!(!rollback_state(&root).unwrap().active);
        let _ = r1;
    }

    #[test]
    fn test_rollback_then_commit_restores_stashed_untracked() {
        // 回退会把未追踪内容移出工作区；回退态直接提交（顶替）后，
        // clear_rollback 会把之前的未追踪内容合并回工作区（不覆盖已存在文件）。
        let root = tmp_root("rbcommituntracked");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 工作区有未追踪内容
        std::fs::write(root.join("new.txt"), "untracked-content").unwrap();
        // 回退 r2：未追踪内容移出工作区进入备份（回退态的工作区必须精确等于目标版本）
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        assert!(
            !root.join("new.txt").exists(),
            "回退后未追踪内容应移出工作区"
        );
        assert_eq!(
            std::fs::read_to_string(root.join(".keinestamp/rollback-backup/new.txt")).unwrap(),
            "untracked-content",
            "未追踪内容原样进备份"
        );

        // 回退态直接提交（顶替）→ 未追踪内容继续保留
        let r3 =
            record_after_rollback(&root, "r3", None, &vec![".keinestamp/".to_string()]).unwrap();
        assert_ne!(r3, r2);
        assert!(
            root.join("new.txt").exists(),
            "提交后未追踪内容仍保留在工作区"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("new.txt")).unwrap(),
            "untracked-content",
            "未追踪内容保持不变"
        );
        assert!(
            !root.join(".keinestamp/rollback-backup").exists(),
            "提交后备份目录已清除"
        );
        let _ = r1;
    }

    #[test]
    fn test_rollback_checked_out_with_stash_no_conflict() {
        // 回退前 dirty（备份到 rollback-backup）+ 纯检出 → 无冲突：
        // 恢复直接执行（检出默认丢弃、回退前改动自动取回）
        let root = tmp_root("rbconf");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 回退前 dirty a.txt（A-DIRTY，备份进 rollback-backup）
        std::fs::write(root.join("a.txt"), "A-DIRTY").unwrap();
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        // 检出 r2 的 a.txt=v2（覆盖 dirty，dirty 已暂存）
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v2");
        // 纯检出（用户未改）∩ 回退前暂存 → 无冲突
        let conflicts = rollback_conflicts(&root).unwrap();
        assert!(
            conflicts.is_empty(),
            "纯检出 + 回退前 dirty 不应冲突: {:?}",
            conflicts
        );
        // 直接恢复（无需确认）→ a.txt = A-DIRTY（回退前改动取回）
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert!(!rollback_state(&root).unwrap().active);
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "A-DIRTY",
            "回退前改动取回"
        );
    }

    #[test]
    fn test_rollback_conflict_resolve() {
        // 回退后修改检出文件（真修改）∩ 回退前暂存 → 冲突 → resolve
        let root = tmp_root("rbconf2");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 回退前 dirty a.txt（A-DIRTY，备份进 rollback-backup）
        std::fs::write(root.join("a.txt"), "A-DIRTY").unwrap();
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        // 回退后修改检出文件（真修改）
        std::fs::write(root.join("a.txt"), "V2-EDITED").unwrap();
        // 冲突检测：真修改（a.txt V2-EDITED）∩ 暂存（a.txt A-DIRTY）
        let conflicts = rollback_conflicts(&root).unwrap();
        assert_eq!(conflicts, vec!["a.txt".to_string()]);
        // undo 直接调用应报冲突
        assert!(undo_rollback(&root, &vec![".keinestamp/".to_string()], None).is_err());
        // resolve：选择"回退前改动"（stashed）→ 恢复后 a.txt = A-DIRTY
        resolve_rollback_conflicts(
            &root,
            &vec![".keinestamp/".to_string()],
            &[("a.txt".to_string(), "stashed".to_string())],
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "A-DIRTY",
            "回退前改动取回"
        );
        assert!(!rollback_state(&root).unwrap().active);
    }

    #[test]
    fn test_rollback_conflict_deleted_file_stashed_choice_restores() {
        let root = tmp_root("rbconfdel");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 回退前 dirty a.txt（A-DIRTY，暂存进 backup）
        std::fs::write(root.join("a.txt"), "A-DIRTY").unwrap();
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        // 回退期间用户删除 a.txt（工作区 D）
        std::fs::remove_file(root.join("a.txt")).unwrap();
        // 冲突：当前改动（D a.txt）∩ 暂存（a.txt A-DIRTY）
        let conflicts = rollback_conflicts(&root).unwrap();
        assert_eq!(conflicts, vec!["a.txt".to_string()]);
        // resolve 选"回退前改动"（stashed）→ a.txt 应恢复为 A-DIRTY（不被 new_dir 删除清单误删）
        resolve_rollback_conflicts(
            &root,
            &vec![".keinestamp/".to_string()],
            &[("a.txt".to_string(), "stashed".to_string())],
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "A-DIRTY",
            "选择回退前改动后文件应恢复（删除清单不覆盖 exclude）"
        );
        assert!(!rollback_state(&root).unwrap().active);
    }

    #[test]
    fn test_rollback_to_latest_applies_changes() {
        let root = tmp_root("rbhead");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // 选 r2（最新）回退 → 回退到 r1，r2 的改动（v2）作为未提交修改
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r1,
            "HEAD = r1（r2 的父）"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v2",
            "r2 改动检出为未提交"
        );
        // status 应显示 a.txt 已修改
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            files.iter().any(|f| f.path == "a.txt"),
            "r2 检出改动应为未提交修改"
        );
        // 撤销回退：HEAD 回 r2，检出改动丢弃（工作区 = r2 内容，干净）
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r2);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v2");
        assert!(!rollback_state(&root).unwrap().active);
    }

    #[test]
    fn test_rollback_first_entry_resets_to_self() {
        let root = tmp_root("rbfirst");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        let r3 = record(&root, "r3", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 首条 r1 回退（无父，旧项目无 init 提交）：reset 自身 + 补 init 提交（.loreignore only）→
        // 工作区 = r1 内容，文件变 untracked（changes 区可重新勾选/修改）
        rollback(&root, &r1, &vec![".keinestamp/".to_string()], false).unwrap();
        let init_id = lore_backend::current_revision(&root).unwrap();
        assert_ne!(init_id, r1, "HEAD = 补的 init 提交（非 r1 自身）");
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v1",
            "工作区 = r1 内容"
        );
        assert!(rollback_state(&root).unwrap().active);
        // status 显示 a.txt untracked（可重新勾选）
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.path == "a.txt" && f.state == LoreState::Untracked),
            "a.txt 应为 untracked"
        );
        // marker：rollback_point = 补的 init；superseded_point = r1；change_files = [a.txt]
        let marker = crate::timeline::read_marker(&root).unwrap().unwrap();
        assert_eq!(marker.rollback_point, init_id);
        assert_eq!(marker.superseded_point, r1);
        assert_eq!(marker.change_files, vec!["a.txt".to_string()]);
        assert!(marker.deleted_files.is_empty());

        // 撤销回退：HEAD 回 r3 + 内容还原
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r3,
            "HEAD 恢复为 r3"
        );
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v3");
        assert!(!rollback_state(&root).unwrap().active);
        let _ = r2;
    }

    #[test]
    fn test_rollback_first_entry_supersede() {
        let root = tmp_root("rbfirstsup");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        let r3 = record(&root, "r3", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 首条回退（无父 → 补 init 提交）后修改 → 记录顶替（新 revision 父 = 补的 init）
        rollback(&root, &r1, &vec![".keinestamp/".to_string()], false).unwrap();
        let init_id = lore_backend::current_revision(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v4").unwrap();
        let r4 =
            record_after_rollback(&root, "r4", None, &vec![".keinestamp/".to_string()]).unwrap();
        let hist = lore_backend::revision_history(&root).unwrap();
        assert_eq!(hist[0].message, "r4");
        assert_eq!(
            hist.len(),
            3,
            "主线 = r4 + 补的 init + r1（r2/r3 顶替出主线）"
        );
        assert_eq!(
            hist[1].metadata.get("kind").map(String::as_str),
            Some("init"),
            "中间是补的 init 提交"
        );
        // r4 真实父 = 补的 init；缓存推导跳过 init 语义层 → parent = r1（回退 r4 时 reset r1 +
        // 检出 r4 改动为 M，语义正确——init 仅作首条回退的空基底）
        assert_eq!(
            lore_backend::revision_parent(&root, &r4)
                .unwrap()
                .as_deref(),
            Some(r1.as_str()),
            "r4 缓存父 = r1"
        );
        assert!(!rollback_state(&root).unwrap().active);
        // timeline 中 r2/r3 标记 superseded（折叠；r1 仍在主线——补的 init 继承其内容）
        let tl =
            crate::timeline::read_timeline(&crate::timeline::timeline_cache_path(&root)).unwrap();
        let sup: Vec<String> = tl
            .entries
            .iter()
            .filter(|e| e.superseded)
            .map(|e| e.message.clone())
            .collect();
        assert_eq!(sup, vec!["r2".to_string(), "r3".to_string()]);
    }

    #[test]
    fn test_rollback_superseded_entry() {
        let root = tmp_root("rbsupentry");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        let r3 = record(&root, "r3", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 回退 r2 → record r4 顶替（主线 r4 + r1，r2/r3 被顶替出主线）
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        std::fs::write(root.join("a.txt"), "v4").unwrap();
        let r4 =
            record_after_rollback(&root, "r4", None, &vec![".keinestamp/".to_string()]).unwrap();

        // 回退被顶替出主线的 r3（折叠区记录）：reset 到其父 r2 + 检出 r3 改动（a.txt v3）
        rollback(&root, &r3, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r2,
            "HEAD = r3 的父 r2"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v3",
            "r3 改动检出"
        );
        let marker = crate::timeline::read_marker(&root).unwrap().unwrap();
        assert_eq!(marker.rollback_point, r2);
        assert_eq!(marker.superseded_point, r3);
        // 撤销回退：HEAD 回 r4（回退前）
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r4);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v4");
        let _ = r1;
    }

    #[test]
    fn test_rollback_to_middle_record_preserves_earlier_content() {
        let root = tmp_root("rbmiddle");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        crate::lore_backend::init_commit(&root).unwrap();

        std::fs::write(root.join("a.txt"), "v1").unwrap();
        std::fs::write(root.join("b.txt"), "b1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("b.txt"), "b2").unwrap();
        let r3 = record(&root, "r3", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 回退到中间记录 r2：HEAD 应是 r2 的父 r1，工作区应是 r2 内容（a=v2, b=b1）。
        // 这验证“回退不会把 r1 之前的内容也丢掉”——r1 的 b1 仍保留在 r2 内容中。
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r1,
            "HEAD = r2 的父 r1"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v2",
            "工作区 = r2 的 a.txt"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "b1",
            "r1 的 b.txt 内容仍保留"
        );

        // 撤销回退应完整回到回退前（r3）内容，而不是停留在中间态
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r3,
            "HEAD 恢复为 r3"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v2",
            "恢复后 a.txt = r3 内容"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "b2",
            "恢复后 b.txt = r3 内容"
        );
    }

    #[test]
    fn test_rollback_removes_files_deleted_in_target_record() {
        let root = tmp_root("rbdelworkspace");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        crate::lore_backend::init_commit(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        std::fs::write(root.join("b.txt"), "b1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // r2 删除 a.txt，并修改 b.txt
        std::fs::remove_file(root.join("a.txt")).unwrap();
        std::fs::write(root.join("b.txt"), "b2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 回退到 r2：工作区应等于 r2 的内容（a.txt 不存在，b.txt=b2）
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        assert!(
            !root.join("a.txt").exists(),
            "回退到 r2 后，r2 已删除的 a.txt 不应出现在工作区"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "b2",
            "b.txt 应为 r2 内容"
        );
        let _ = r1;
    }

    #[test]
    fn test_rollback_with_loreignore_change() {
        // .loreignore 是自动记录文件（每次记录 --force stage 提交）：
        // 记录间修改它 → 回退该记录（change_files 过滤 .loreignore，不检出）→
        // 恢复 branch_reset(head_before) 前须把 .loreignore 还原到目标树版本（否则 dirty 校验卡）
        let root = tmp_root("rblgig");
        create_repo(&root).unwrap();
        std::fs::write(root.join(".loreignore"), "*.tmp\n").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // 修改 .loreignore（加规则）→ r2 记录（自动提交新 .loreignore）
        std::fs::write(root.join(".loreignore"), "*.tmp\n*.bak\n").unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 回退 r2 → 目标 r1；.loreignore 不应出现在 change_files（过滤）
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        let marker = crate::timeline::read_marker(&root).unwrap().unwrap();
        assert!(
            !marker
                .change_files
                .iter()
                .any(|p| p == crate::hidden::LOREIGNORE),
            "change_files 不应含 .loreignore: {:?}",
            marker.change_files
        );
        // 恢复：branch_reset(head_before=r2) 前 reset_loreignore_to 还原 .loreignore → 成功
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert!(!rollback_state(&root).unwrap().active);
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r2,
            "HEAD 恢复为 r2"
        );
        let _ = r1;
    }

    #[test]
    fn test_rollback_consecutive_discard_moves_untracked_to_discard_backup() {
        // 连续回退：回退期间新建的 untracked 视为真修改（必须先确认）；
        // 确认丢弃后移入 .keinestamp/discard-backup-*（可找回），不物理删除
        let root = tmp_root("rbconsuntracked");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        let r3 = record(&root, "r3", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 首次回退 r2 → 回退期间新建 untracked（用户真实工作，必须计入真修改）
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        std::fs::write(root.join("new.txt"), "n").unwrap();
        assert!(
            rollback_modified_files(&root)
                .unwrap()
                .contains(&"new.txt".to_string()),
            "回退期间新建的 untracked 必须计入真修改"
        );
        // 连续回退 r3 未确认 → 拒绝
        let err = rollback(&root, &r3, &vec![".keinestamp/".to_string()], false).unwrap_err();
        assert!(err.to_string().contains("[code:rollback_discard_confirm]"), "err: {err}");
        assert!(root.join("new.txt").exists(), "拒绝时不得动用户文件");
        // 确认丢弃 → 文件移入 discard-backup，可找回
        rollback(&root, &r3, &vec![".keinestamp/".to_string()], true).unwrap();
        assert!(!root.join("new.txt").exists(), "丢弃后工作区不再有该文件");
        let found = std::fs::read_dir(root.join(".keinestamp"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("discard-backup"))
            .any(|e| e.path().join("new.txt").is_file());
        assert!(found, "丢弃的文件必须留在 discard-backup 里可找回");
        let _ = r1;
    }

    #[test]
    fn test_undo_rollback_deleted_not_confirm() {
        // 回退删除标记（deleted_files）属检出的一部分：无真修改时不触发恢复确认，
        // 恢复直接执行（branch_reset(head_before) 自动删除该文件）
        let root = tmp_root("rbdelconfirm");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // r2 删除 a.txt（D 提交）
        std::fs::remove_file(root.join("a.txt")).unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 回退 r2 → 目标 r1（a.txt 存在 = 回退删除检出，deleted_files=[a.txt]）
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        let marker = crate::timeline::read_marker(&root).unwrap().unwrap();
        assert_eq!(
            marker.deleted_files,
            vec!["a.txt".to_string()],
            "回退删除标记"
        );
        // 无真修改 → 恢复直接执行（不报"需要确认"）
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert!(!rollback_state(&root).unwrap().active);
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r2,
            "HEAD 恢复为 r2"
        );
        assert!(
            !root.join("a.txt").exists(),
            "恢复后 a.txt 不存在（head_before 树无）"
        );
    }

    #[test]
    fn test_undo_rollback_confirm_modified() {
        // 恢复确认：changes 区有已修改内容（非纯检出）→ 未确认报错；确认丢弃后恢复成功
        let root = tmp_root("rbundoc");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // 回退 r2 → 检出 a.txt（v2）；用户修改检出内容 → 真修改
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        std::fs::write(root.join("a.txt"), "V2-EDITED").unwrap();
        // 未确认（None）→ 报"恢复需要确认"
        let err = undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap_err();
        assert!(err.to_string().contains("[code:restore_confirm]"), "err: {err}");
        // 确认丢弃（Some(true)）→ 恢复成功，a.txt = r2 树版（v2，修改丢弃）
        undo_rollback(&root, &vec![".keinestamp/".to_string()], Some(true)).unwrap();
        assert!(!rollback_state(&root).unwrap().active);
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v2",
            "丢弃后 = 回退前版本"
        );
        let _ = r1;
    }

    #[test]
    fn test_undo_rollback_keep_modified() {
        // 恢复时选择"留下修改"（Some(false)）：已修改的检出内容取回（恢复后 = 修改版）
        let root = tmp_root("rbkeep");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        std::fs::write(root.join("a.txt"), "V2-EDITED").unwrap();
        // 留下（Some(false)）→ 恢复后 a.txt = V2-EDITED（修改带回）
        undo_rollback(&root, &vec![".keinestamp/".to_string()], Some(false)).unwrap();
        assert!(!rollback_state(&root).unwrap().active);
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "V2-EDITED",
            "留下修改 = 修改版带回"
        );
        let _ = r1;
    }

    #[test]
    fn test_delete_entry_survives_rebuild() {
        // 删除条目（tombstone）→ 后续记录（rebuild_cache）不把被删条目拉回
        let root = tmp_root("rbdelkeep");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 删除 r2 条目（tombstone）
        let tl_path = crate::timeline::timeline_cache_path(&root);
        crate::timeline::remove_entry(&tl_path, &r2).unwrap();
        let tl = crate::timeline::read_timeline(&tl_path).unwrap();
        assert_eq!(tl.entries.len(), 1, "r2 已删除");
        assert!(tl.removed_entries.contains(&r2), "tombstone 记录");

        // 新记录触发 rebuild_cache → r2 不应被拉回
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        record(&root, "r3", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        let tl = crate::timeline::read_timeline(&tl_path).unwrap();
        let msgs: Vec<&str> = tl.entries.iter().map(|e| e.message.as_str()).collect();
        assert!(
            !msgs.contains(&"r2"),
            "被删条目不应被 rebuild 拉回: {:?}",
            msgs
        );
    }

    #[test]
    fn test_record_selected_subset_with_chinese_filenames() {
        // 中文/空格文件名场景：勾选子集 → 只提交勾选（现象 1 复现验证）
        let root = tmp_root("rbcn");
        create_repo(&root).unwrap();
        std::fs::write(root.join(".loreignore"), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(root.join("b.txt"), "b").unwrap();
        std::fs::create_dir_all(root.join("refer").join("test")).unwrap();
        std::fs::write(
            root.join("refer/test/ChatGPT Image 2026年7月24日 17_23_04.png"),
            "img1",
        )
        .unwrap();
        std::fs::write(
            root.join("refer/test/ChatGPT Image 2026年7月24日 19_45_30.png"),
            "img2",
        )
        .unwrap();
        // 勾选 a/b（不选中文文件）
        let files = vec!["a.txt".to_string(), "b.txt".to_string()];
        record(
            &root,
            "user1",
            None,
            Some(&files),
            &vec![".keinestamp/".to_string()],
        )
        .unwrap();
        // 断言：提交只含 a/b + .loreignore（不含 refer 中文文件）
        let hist = lore_backend::revision_history(&root).unwrap();
        let out = lore_backend::run_lore(&root, &["repository", "dump", "--revision", &hist[0].id])
            .unwrap();
        assert!(out.contains("a.txt"), "应提交 a.txt");
        assert!(out.contains("b.txt"), "应提交 b.txt");
        assert!(!out.contains("refer/"), "不应提交 refer 文件: {}", out);
    }

    #[test]
    fn test_record_filters_directory_paths() {
        // files 含目录路径（`lore stage <目录>` = 目录下全部 dirty 文件——前端勾选 UI 的
        // 目录残留会让未勾选文件被提交）→ 只提交勾选文件，目录路径丢弃
        let root = tmp_root("dirpaths");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::create_dir_all(root.join("modeling")).unwrap();
        std::fs::write(root.join("modeling/model.blend"), "m1").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(
            &root,
            "r1",
            None,
            Some(&["a.txt".to_string(), "modeling/".to_string()]),
            &vec![".keinestamp/".to_string()],
        )
        .unwrap();
        let out =
            lore_backend::run_lore(&root, &["repository", "dump", "--revision", &r1]).unwrap();
        assert!(out.contains("a.txt"), "提交含 a.txt");
        assert!(!out.contains("modeling"), "目录下文件未被提交: {}", out);
        // 未勾选文件仍在工作区（untracked）
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.path == "modeling/model.blend" && f.state == LoreState::Untracked),
            "modeling/model.blend 仍 untracked"
        );
    }

    #[test]
    fn test_record_filters_directory_path_without_slash() {
        // 前端文件树节点可能把目录写成不带尾斜杠的 `modeling`；若漏到后端，
        // `lore stage modeling` 会把整个目录下 dirty 文件全提交。这里验证会被过滤。
        let root = tmp_root("dirnoslash");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::create_dir_all(root.join("modeling")).unwrap();
        std::fs::write(root.join("modeling/model.blend"), "m1").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(
            &root,
            "r1",
            None,
            Some(&["a.txt".to_string(), "modeling".to_string()]),
            &vec![".keinestamp/".to_string()],
        )
        .unwrap();
        let out =
            lore_backend::run_lore(&root, &["repository", "dump", "--revision", &r1]).unwrap();
        assert!(out.contains("a.txt"), "提交含 a.txt");
        assert!(
            !out.contains("modeling"),
            "无尾斜杠目录路径不应提交目录内容: {}",
            out
        );
        // 未勾选的目录文件仍 untracked
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.path == "modeling/model.blend" && f.state == LoreState::Untracked),
            "modeling/model.blend 仍 untracked"
        );
    }

    #[test]
    fn test_record_filters_deleted_directory_path_even_if_not_on_disk() {
        // 用户勾选文件时可能残留“已删除目录”的路径（无尾斜杠）。该目录已不在磁盘，
        // 但仍是 HEAD 树中文件的前缀；绝不能把它当目录 stage，否则会把整个目录删除一起提交。
        let root = tmp_root("deldirpath");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        crate::lore_backend::init_commit(&root).unwrap();
        std::fs::create_dir_all(root.join("refer/C")).unwrap();
        std::fs::write(root.join("refer/C/a.png"), "img").unwrap();
        std::fs::write(root.join("b.txt"), "b1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 删除整个 refer/C，并修改 b.txt
        std::fs::remove_dir_all(root.join("refer/C")).unwrap();
        std::fs::write(root.join("b.txt"), "b2").unwrap();
        // 用户勾选了 b.txt，但选择里残留了已删除目录路径 refer/C
        let r2 = record(
            &root,
            "r2",
            None,
            Some(&["b.txt".to_string(), "refer/C".to_string()]),
            &vec![".keinestamp/".to_string()],
        )
        .unwrap();
        assert_ne!(r1, r2);
        // r2 树仍应包含 refer/C/a.png（删除未被提交），b.txt 已更新
        let out =
            lore_backend::run_lore(&root, &["repository", "dump", "--revision", &r2]).unwrap();
        assert!(
            out.contains("refer/C/a.png"),
            "已删除目录不应被目录路径带入提交: {}",
            out
        );
        assert!(out.contains("b.txt"), "勾选的 b.txt 应提交: {}", out);
    }

    #[test]
    fn test_record_does_not_commit_unselected_deleted_file() {
        // 用户只勾选 b.txt，a.txt 是已删除但未勾选 → 新提交不应把 a.txt 的删除一起提交
        let root = tmp_root("unseldel");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "a1").unwrap();
        std::fs::write(root.join("b.txt"), "b1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // 删除 a.txt（tracked → Lore 报 D），只改 b.txt
        std::fs::remove_file(root.join("a.txt")).unwrap();
        std::fs::write(root.join("b.txt"), "b2").unwrap();
        let r2 = record(
            &root,
            "r2",
            None,
            Some(&["b.txt".to_string()]),
            &vec![".keinestamp/".to_string()],
        )
        .unwrap();
        assert_ne!(r1, r2);
        // 新提交树仍包含 a.txt（删除未被提交），b.txt 是 v2
        let out =
            lore_backend::run_lore(&root, &["repository", "dump", "--revision", &r2]).unwrap();
        assert!(out.contains("a.txt"), "未勾选的删除不应进入新提交: {}", out);
        assert!(out.contains("b.txt"), "勾选的 b.txt 应进入新提交: {}", out);
        // 工作区仍处于 a.txt 已删除的未提交状态
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.path == "a.txt" && f.state == LoreState::Deleted),
            "a.txt 删除应仍未提交: {:?}",
            files
                .iter()
                .map(|f| (&f.path, &f.state))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_staged_residue_does_not_pollute_record() {
        // 残留 staged（stage 文件但不提交）→ record 勾选子集 → 只提交勾选（残留不带入）
        let root = tmp_root("stagedres");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        std::fs::write(root.join("b.txt"), "v2").unwrap();
        // 制造残留：stage a.txt 但不提交（模拟异常残留）
        lore_backend::run_lore(&root, &["stage", "a.txt"]).unwrap();
        // record 只勾选 b.txt → 提交只含 b.txt + .loreignore（残留 a.txt 不被提交）
        let r1 = record(
            &root,
            "r1",
            None,
            Some(&["b.txt".to_string()]),
            &vec![".keinestamp/".to_string()],
        )
        .unwrap();
        let out =
            lore_backend::run_lore(&root, &["repository", "dump", "--revision", &r1]).unwrap();
        let paths: Vec<String> = out
            .lines()
            .filter(|l| l.contains(" addr "))
            .filter_map(|l| l.split_whitespace().next().map(|p| p.to_string()))
            .filter(|p| !p.ends_with('/'))
            .collect();
        assert!(paths.contains(&"b.txt".to_string()), "提交含 b.txt");
        assert!(
            paths.contains(&".loreignore".to_string()),
            "提交含 .loreignore"
        );
        assert!(!paths.contains(&"a.txt".to_string()), "残留 a.txt 未被提交");
        // 残留已清理：a.txt 仍为 untracked（未提交）
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.path == "a.txt" && f.state == LoreState::Untracked),
            "a.txt 仍 untracked"
        );
    }

    #[test]
    fn test_first_rollback_missing_files_on_disk() {
        // 树有磁盘无（记录后文件被删/改名）→ remove NotFound 视为已删 → 回退成功 + 文件 untracked
        let root = tmp_root("rbfirstmiss");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        std::fs::write(root.join("b.txt"), "v2").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // 模拟磁盘文件被删（tracked 删除）+ 新 untracked 文件（模拟改名）
        std::fs::remove_file(root.join("a.txt")).unwrap();
        std::fs::write(root.join("c.txt"), "new").unwrap();
        // 回退首条（无父）→ 补 init → 全部文件写回 untracked（回退成功，不丢文件）
        rollback(&root, &r1, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v1",
            "a.txt 写回"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "v2",
            "b.txt 写回"
        );
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.path == "a.txt" && f.state == LoreState::Untracked),
            "a.txt untracked"
        );
        assert!(
            files
                .iter()
                .any(|f| f.path == "b.txt" && f.state == LoreState::Untracked),
            "b.txt untracked"
        );
        // 恢复：HEAD 回 r1 + 文件还原
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r1,
            "HEAD 恢复为 r1"
        );
        assert!(!rollback_state(&root).unwrap().active);
    }

    #[test]
    fn test_rollback_to_init_creates_parent_dirs() {
        // 回退到 init（树 = 仅 .loreignore）后工作区目录被清空，检出嵌套路径文件
        // 必须先建父目录（lore file reset 不创建，实测 os error 2）
        let root = tmp_root("rbnestdirs");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::create_dir_all(root.join("refer")).unwrap();
        std::fs::create_dir_all(root.join("modeling/deep")).unwrap();
        std::fs::write(root.join("refer/back.png"), "r1").unwrap();
        std::fs::write(root.join("modeling/deep/a.blend"), "m1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        assert_eq!(
            lore_backend::revision_parent(&root, &r1)
                .unwrap()
                .as_deref(),
            None,
            "无 init 提交（直接 create_repo）——走 None 分支补 init"
        );
        // 回退首条：None 分支（reset 自身 + 补 init + 写回）——嵌套目录文件写回需建父目录
        rollback(&root, &r1, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("refer/back.png")).unwrap(),
            "r1",
            "refer/back.png 写回（父目录已建）"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("modeling/deep/a.blend")).unwrap(),
            "m1",
            "modeling/deep/a.blend 写回（嵌套父目录已建）"
        );
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.path == "refer/back.png" && f.state == LoreState::Untracked),
            "refer/back.png untracked"
        );
        // 恢复：HEAD 回 r1，目录文件还原
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r1);
        assert!(!rollback_state(&root).unwrap().active);
    }

    #[test]
    fn test_rollback_some_branch_nested_dirs() {
        // 用户场景：init 提交 + 记录嵌套目录文件 → 回退（Some 分支 reset 到 init）→
        // branch reset 清空工作区目录 → file reset 检出嵌套路径须先建父目录
        let root = tmp_root("rbsomenest");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        crate::lore_backend::init_commit(&root).unwrap();
        std::fs::create_dir_all(root.join("refer")).unwrap();
        std::fs::write(root.join("refer/back.png"), "r1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // 回退到 init（Some 分支）→ 检出 refer/back.png（refer/ 已被 reset 清空）
        rollback(&root, &r1, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("refer/back.png")).unwrap(),
            "r1",
            "检出成功（父目录已建）"
        );
        let files = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            files
                .iter()
                .any(|f| f.path == "refer/back.png" && f.state == LoreState::Untracked),
            "refer/back.png untracked"
        );
        // 恢复：HEAD 回 r1
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r1);
        assert!(!rollback_state(&root).unwrap().active);
    }

    #[test]
    fn test_rollback_untracked_semantics() {
        // 未跟踪文件有两种身份（2026-10 审查 P0-1 修正）：
        // - 回退检出产物（在 marker.change_files 内）→ 丢弃不需要确认
        // - 回退期间用户新建（不在 change_files）→ 属于真修改，丢弃前**必须**确认，
        //   否则连续回退会在没有任何提示的情况下把用户的工作删掉
        let root = tmp_root("rbuntracked");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // 回退 r2（父 = r1）→ 检出 a.txt（v2）
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        // untracked 残留（不在树）+ 真新文件（untracked）
        std::fs::write(root.join("leftover.txt"), "残留").unwrap();
        std::fs::write(root.join("newfile.txt"), "新文件").unwrap();
        let modified = rollback_modified_files(&root).unwrap();
        assert!(
            modified.contains(&"leftover.txt".to_string()),
            "回退期间新建的 untracked 必须计入真修改: {modified:?}"
        );
        assert!(
            modified.contains(&"newfile.txt".to_string()),
            "回退期间新建的 untracked 必须计入真修改: {modified:?}"
        );
        // 修改检出内容（a.txt 改为 v3）→ 算修改
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        let modified2 = rollback_modified_files(&root).unwrap();
        assert!(
            modified2.contains(&"a.txt".to_string()),
            "修改检出内容算修改: {modified2:?}"
        );
        // 未确认时必须拒绝
        let err = undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap_err();
        assert!(err.to_string().contains("需要确认"), "err: {err}");
        // 确认丢弃 → 恢复成功，且用户新建的 untracked 仍然被带回工作区（不是被删）
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        undo_rollback(&root, &vec![".keinestamp/".to_string()], Some(true)).unwrap();
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r2);
        assert!(!rollback_state(&root).unwrap().active);
        assert_eq!(
            std::fs::read_to_string(root.join("newfile.txt")).unwrap(),
            "新文件",
            "恢复不得删除用户新建的未跟踪文件"
        );
        let _ = r1;
    }

    #[test]
    fn test_rollback_with_space_filenames() {
        // 含空格文件名（dump 行 `<path> id ...`——split_whitespace 截断路径）→
        // " id " 分隔解析完整路径，回退写回成功
        let root = tmp_root("rbspace");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::create_dir_all(root.join("refer/test")).unwrap();
        std::fs::write(root.join("refer/示例项目新1皮三视图 拷贝.png"), "v1").unwrap();
        std::fs::write(
            root.join("refer/test/ChatGPT Image 2026年7月24日 17_23_04.png"),
            "img1",
        )
        .unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // 首条回退（None 分支：补 init + 写回）——含空格文件完整写回
        rollback(&root, &r1, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("refer/示例项目新1皮三视图 拷贝.png")).unwrap(),
            "v1",
            "含空格文件写回（完整路径）"
        );
        assert_eq!(
            std::fs::read_to_string(
                root.join("refer/test/ChatGPT Image 2026年7月24日 17_23_04.png")
            )
            .unwrap(),
            "img1",
            "深层含空格文件写回"
        );
        let marker = crate::timeline::read_marker(&root).unwrap().unwrap();
        assert!(
            marker
                .change_files
                .contains(&"refer/示例项目新1皮三视图 拷贝.png".to_string()),
            "change_files 含完整路径"
        );
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r1);
    }

    #[test]
    fn test_rollback_ignored_file_checked_out() {
        // 忽略文件回退：忽略前提交的文件，忽略后工作区被改（v2 未提交）→ 回退所选版本时
        // 只检出该记录（r2）真正改动的文件；a.txt 在 r1/r2 树中都是 v1、未被 r2 修改，
        // 所以不属于 r2 的 change_files，工作区保留 v2。
        let root = tmp_root("rbignored");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // 忽略 a.txt + 工作区改为 v2（被忽略不 stage）+ 新增 b.txt（有改动可记录）
        std::fs::write(
            root.join(crate::hidden::LOREIGNORE),
            ".keinestamp/\na.txt\n",
        )
        .unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        std::fs::write(root.join("b.txt"), "b1").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // r2 树保留 a.txt（v1——忽略只影响后续 stage，不移除树内旧版本）
        let out =
            lore_backend::run_lore(&root, &["repository", "dump", "--revision", &r2]).unwrap();
        assert!(out.contains("a.txt"), "r2 树保留 a.txt");
        // 回退 r2（Some 分支，父 = r1）→ 只检出 r2 相对 r1 的改动：b.txt，不覆盖忽略文件 a.txt
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v2",
            "忽略文件不属于该记录改动，回退不覆盖工作区 v2"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "b1",
            "b.txt 检出"
        );
        let marker = crate::timeline::read_marker(&root).unwrap().unwrap();
        assert!(
            marker.change_files.contains(&"b.txt".to_string()),
            "b.txt 算检出文件"
        );
        assert!(
            !marker.change_files.contains(&"a.txt".to_string()),
            "未改动的忽略文件不算检出文件"
        );
        // 恢复：HEAD 回 r2；a.txt 不是检出文件，仍保持 v2。
        // 由于 a.txt 是回退期间保留的普通修改，恢复需确认；选择“留下”以保留 v2。
        undo_rollback(&root, &vec![".keinestamp/".to_string()], Some(false)).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r2,
            "HEAD 恢复为 r2"
        );
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v2");
        assert!(!rollback_state(&root).unwrap().active);
        let _ = r1;
    }

    #[test]
    fn test_init_commit_and_first_rollback_untracked() {
        // init 提交（.loreignore，kind=init）→ 首条用户记录有父 →
        // 回退首条 = 回到 init（用户文件检出为 untracked，changes 区可重新勾选）
        let root = tmp_root("rbinit");
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        crate::lore_backend::init_commit(&root).unwrap();
        let hist = lore_backend::revision_history(&root).unwrap();
        assert_eq!(hist.len(), 1, "init 提交存在");
        assert_eq!(
            hist[0].metadata.get("kind").map(String::as_str),
            Some("init")
        );

        std::fs::write(root.join("a.txt"), "v1").unwrap();
        std::fs::write(root.join("b.txt"), "v2").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        // 首条用户记录父 = init
        let parent = lore_backend::revision_parent(&root, &r1).unwrap().unwrap();
        assert_eq!(parent, hist[0].id, "首条用户记录父 = init 提交");

        // 回退首条 → 目标 = init → a/b 检出为 untracked（changes 区可显示）
        rollback(&root, &r1, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            hist[0].id,
            "HEAD = init"
        );
        let marker = crate::timeline::read_marker(&root).unwrap().unwrap();
        assert_eq!(marker.rollback_point, hist[0].id);
        assert!(
            marker.change_files.contains(&"a.txt".to_string()),
            "change_files 含 a.txt"
        );
        assert!(
            marker.change_files.contains(&"b.txt".to_string()),
            "change_files 含 b.txt"
        );
        // 工作区文件存在（检出）且是 untracked（HEAD=init 树无）
        assert!(
            root.join("a.txt").exists() && root.join("b.txt").exists(),
            "检出文件在工作区"
        );
        let lines = changed_files(&root, &vec![".keinestamp/".to_string()]).unwrap();
        assert!(
            lines
                .iter()
                .any(|f| f.path == "a.txt" && f.state == LoreState::Untracked),
            "a.txt 应为 untracked"
        );
        // 恢复：HEAD 回 r1，a/b 还原
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r1,
            "HEAD 恢复为 r1"
        );
        assert!(!rollback_state(&root).unwrap().active);
    }

    #[test]
    fn test_rollback_failure_restores_backup() {
        // 回退失败（目标 revision 不可用）时：已备份的 dirty 应还原回工作区（否则文件"消失"）
        let root = tmp_root("rbfail");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        std::fs::write(root.join("b.txt"), "b1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        let _ = (r1, r2);

        // dirty：b.txt 修改 + untracked 新文件
        std::fs::write(root.join("b.txt"), "B-DIRTY").unwrap();
        std::fs::write(root.join("new.txt"), "n").unwrap();
        // 目标 revision 不存在 → revision info 失败 → 回退失败（备份已执行）
        let err = rollback(
            &root,
            "deadbeefdeadbeefdeadbeefdeadbeef",
            &vec![".keinestamp/".to_string()],
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("failed"), "err: {err}");
        assert!(!rollback_state(&root).unwrap().active, "失败不应留下回退态");
        // dirty 还原回工作区（备份取回），数据不丢
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "B-DIRTY",
            "dirty 文件还原"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("new.txt")).unwrap(),
            "n",
            "untracked 文件还原"
        );
        assert!(
            !rollback_backup_dir(&root).exists(),
            "失败后备份目录已还原并清理"
        );
    }

    #[test]
    fn test_rollback_consecutive_requires_discard() {
        let root = tmp_root("rbcons");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        let r3 = record(&root, "r3", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 首次回退 r2（备份到主目录，head_before = r3）
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        let m1 = crate::timeline::read_marker(&root).unwrap().unwrap();
        assert_eq!(m1.head_before, r3);
        // 纯检出：修改判定为空（检出内容 == hash）
        assert!(
            rollback_modified_files(&root).unwrap().is_empty(),
            "纯检出不算修改"
        );
        // 用户真修改检出文件 a.txt
        std::fs::write(root.join("a.txt"), "V2-EDITED").unwrap();
        assert_eq!(
            rollback_modified_files(&root).unwrap(),
            vec!["a.txt".to_string()]
        );
        // 连续回退 r3：真修改未确认时报错
        let err = rollback(&root, &r3, &vec![".keinestamp/".to_string()], false).unwrap_err();
        assert!(err.to_string().contains("[code:rollback_discard_confirm]"), "err: {err}");
        // 连续回退 r3 仍处于 r2 回退态（未跳转）
        assert!(rollback_state(&root).unwrap().active);
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r1);
        // 丢弃确认后继续回退：head_before 沿用首次（r3）→ 恢复回到最初
        rollback(&root, &r3, &vec![".keinestamp/".to_string()], true).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r2,
            "HEAD = r3 的父 r2"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v3",
            "r3 改动检出"
        );
        let m2 = crate::timeline::read_marker(&root).unwrap().unwrap();
        assert_eq!(m2.head_before, r3, "head_before 始终为首回退前");
        // 恢复：回到最初回退前（r3），工作区干净无中间态残留
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r3);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v3");
        assert!(!rollback_state(&root).unwrap().active);
        let _ = r1;
    }

    #[test]
    fn test_rollback_checked_out_not_modified() {
        let root = tmp_root("rbchecked");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        let r3 = record(&root, "r3", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        let _ = r1;
        let _ = r3;

        // 回退 r2 → 纯检出（a.txt = v2）
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            rollback_modified_files(&root).unwrap(),
            Vec::<String>::new(),
            "纯检出不算修改"
        );
        // 连续回退 r3：只显示"已检出"不阻碍回退 → 不弹窗自动丢弃检出继续
        rollback(&root, &r3, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r2,
            "HEAD = r3 的父 r2"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v3",
            "r3 改动检出"
        );
        // 恢复：回到最初（r3）干净
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r3);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v3");
        assert!(!rollback_state(&root).unwrap().active);
        let _ = r1;
    }

    #[test]
    fn test_rollback_undo_with_added_file() {
        // 回退的记录含新增文件（HEAD 树无 → untracked）→ undo 应成功（丢弃检出新增）
        let root = tmp_root("rbadd");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("new.txt"), "new-data").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 回退 r2（新增 new.txt 检出 → untracked）
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r1);
        assert!(root.join("new.txt").exists(), "检出新增文件在工作区");
        // 恢复：应成功（丢弃 untracked 检出新增）
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(
            lore_backend::current_revision(&root).unwrap(),
            r2,
            "HEAD 恢复为 r2"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("new.txt")).unwrap(),
            "new-data",
            "r2 树含 new.txt"
        );
        assert!(!rollback_state(&root).unwrap().active);
        let _ = r1;
    }

    #[test]
    fn test_rollback_consecutive_discard_drops_mid_edits() {
        let root = tmp_root("rbconsedit");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        std::fs::write(root.join("b.txt"), "b1").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        let r3 = record(&root, "r3", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        // 首次回退 r2 → 回退期间用户编辑 b.txt（非检出文件，也算真修改）→ 连续回退 r3 需确认
        rollback(&root, &r2, &vec![".keinestamp/".to_string()], false).unwrap();
        std::fs::write(root.join("b.txt"), "B-MID").unwrap();
        assert_eq!(
            rollback_modified_files(&root).unwrap(),
            vec!["b.txt".to_string()],
            "编辑非检出文件也算修改"
        );
        let err = rollback(&root, &r3, &vec![".keinestamp/".to_string()], false).unwrap_err();
        assert!(err.to_string().contains("[code:rollback_discard_confirm]"), "err: {err}");
        // 丢弃确认后继续
        rollback(&root, &r3, &vec![".keinestamp/".to_string()], true).unwrap();
        // 丢弃：b.txt 中间编辑被还原到 HEAD（r2 树 = b1）
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "b1",
            "中间编辑已丢弃"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "v3",
            "r3 改动检出"
        );
        // 恢复：回到最初（r3），无 b.txt 残留
        undo_rollback(&root, &vec![".keinestamp/".to_string()], None).unwrap();
        assert_eq!(lore_backend::current_revision(&root).unwrap(), r3);
        assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "b1");
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "v3");
        assert!(!rollback_state(&root).unwrap().active);
        let _ = r1;
    }

    #[test]
    fn test_export_entry_and_diff() {
        let root = tmp_root("pe");
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let r1 = record(&root, "r1", None, None, &vec![".keinestamp/".to_string()]).unwrap();
        std::fs::write(root.join("a.txt"), "y").unwrap();
        let r2 = record(&root, "r2", None, None, &vec![".keinestamp/".to_string()]).unwrap();

        let dest = tmp_root("pe_dest");
        export_entry(&root, &r1, &dest).unwrap();
        assert_eq!(std::fs::read_to_string(dest.join("a.txt")).unwrap(), "x");
        let _ = r2;
    }

    // ---- PR-1 回归测试：回退链路的 untracked 语义与备份安全 ----


    #[test]
    fn test_restore_does_not_copy_backup_meta_to_project_root() {
        // 备份目录里的 backup-meta.json 是内部元数据，复制到工作区会凭空多出文件，
        // 下一次 record 还会把它提交进历史（2026-10 复核发现的回归）
        let root = tmp_root("rbmeta");
        let hidden = vec![".keinestamp/".to_string()];
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &hidden).unwrap();
        std::fs::write(root.join("untracked.txt"), "u").unwrap();
        rollback(&root, &r1, &hidden, false).unwrap();
        assert!(
            rollback_backup_dir(&root).join("backup-meta.json").is_file(),
            "前置：回退应写入 backup-meta.json"
        );
        undo_rollback(&root, &hidden, None).unwrap();
        assert!(
            !root.join("backup-meta.json").exists(),
            "backup-meta.json 不得被还原到项目根"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_tag_category_roundtrip() {
        // lore 对长键（tag_category，12 字符）不补空格：`tag_category: painting`。
        // 解析器如果要求「键后有空格」就会把应用自己写的元数据全部读丢（复核 P1 回归）
        let root = tmp_root("tagcat");
        let hidden = vec![".keinestamp/".to_string()];
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        record_with_category(
            &root,
            "cat",
            Some("painting"),
            Some("painting"),
            None,
            None,
            &hidden,
        )
        .unwrap();
        let tl = crate::timeline::read_timeline(&crate::timeline::timeline_cache_path(&root)).unwrap();
        let e = tl.entries.last().unwrap();
        assert_eq!(
            e.tag_category.as_deref(),
            Some("painting"),
            "tag_category（长键、无补空格）必须能解析回来"
        );
        assert_eq!(e.tag.as_deref(), Some("painting"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_milestone_survives_rebuild() {
        // ★ 只存在于 timeline.json（lore 无法回写已提交 revision 的 metadata），
        // 重建缓存必须沿用旧值，否则下一次记录就把里程碑抹掉（审查 P1-7）
        let root = tmp_root("mskeep");
        let hidden = vec![".keinestamp/".to_string()];
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        let r1 = record(&root, "r1", None, None, &hidden).unwrap();

        let tp = crate::timeline::timeline_cache_path(&root);
        crate::timeline::set_entry_milestone(&tp, &r1, true).unwrap();

        std::fs::write(root.join("a.txt"), "v2").unwrap();
        record(&root, "r2", None, None, &hidden).unwrap();

        let tl = crate::timeline::read_timeline(&tp).unwrap();
        let e = tl.entries.iter().find(|e| e.id == r1).unwrap();
        assert!(e.milestone, "里程碑必须跨重建保留");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_record_many_files_batches_argv() {
        // Windows 命令行 32 KB 上限：一次把上千个路径塞进 lore stage 会 os error 206。
        // 1200 个约 45 字节的路径 ≈ 54 KB，必须被自动分批（审查 P1-2）。
        let root = tmp_root("manyfiles");
        let hidden = vec![".keinestamp/".to_string()];
        create_repo(&root).unwrap();
        std::fs::write(root.join(crate::hidden::LOREIGNORE), ".keinestamp/\n").unwrap();
        std::fs::create_dir_all(root.join("tex")).unwrap();
        for i in 0..1200 {
            std::fs::write(
                root.join(format!("tex/albedo_variant_{:04}_highres.png", i)),
                b"x",
            )
            .unwrap();
        }
        let rev = record(&root, "bulk", None, None, &hidden).unwrap();
        let tree = lore_backend::dump_tree_entries(&root, &rev).unwrap();
        assert!(
            tree.len() >= 1200,
            "全部文件都应入库，实际 {}",
            tree.len()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn test_first_rollback_moves_untracked_into_backup() {
        let root = tmp_root("rbu");
        let hidden = vec![".keinestamp/".to_string()];
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        record(&root, "r1", None, None, &hidden).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &hidden).unwrap();

        std::fs::write(root.join("my_new_work.txt"), "PRECIOUS").unwrap();

        rollback(&root, &r2, &hidden, false).unwrap();

        assert!(
            !root.join("my_new_work.txt").exists(),
            "首次回退必须把 untracked 移出工作区（否则连续回退会静默删除它）"
        );
        let stashed = rollback_backup_dir(&root).join("my_new_work.txt");
        assert!(stashed.is_file(), "untracked 必须备份到 rollback-backup");
        assert_eq!(std::fs::read_to_string(&stashed).unwrap(), "PRECIOUS");

        undo_rollback(&root, &hidden, None).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("my_new_work.txt")).unwrap(),
            "PRECIOUS",
            "恢复必须把 untracked 带回工作区"
        );
    }

    #[test]
    fn test_continuous_rollback_new_untracked_requires_confirm() {
        let root = tmp_root("rbnew");
        let hidden = vec![".keinestamp/".to_string()];
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        record(&root, "r1", None, None, &hidden).unwrap();
        std::fs::write(root.join("a.txt"), "v2").unwrap();
        let r2 = record(&root, "r2", None, None, &hidden).unwrap();
        std::fs::write(root.join("a.txt"), "v3").unwrap();
        let r3 = record(&root, "r3", None, None, &hidden).unwrap();

        rollback(&root, &r2, &hidden, false).unwrap();

        std::fs::write(root.join("work_in_progress.txt"), "WIP").unwrap();

        let modified = rollback_modified_files(&root).unwrap();
        assert!(
            modified.iter().any(|p| p == "work_in_progress.txt"),
            "回退期间新建的 untracked 必须计入真修改（否则丢弃时不弹确认），实际: {:?}",
            modified
        );

        let err = rollback(&root, &r3, &hidden, false).unwrap_err();
        assert!(
            err.to_string().contains("[code:rollback_discard_confirm]"),
            "未确认时必须拒绝丢弃，实际: {err}"
        );
        assert!(
            root.join("work_in_progress.txt").exists(),
            "被拒绝的连续回退不得动用户文件"
        );

        rollback(&root, &r3, &hidden, true).unwrap();
        assert!(
            !root.join("work_in_progress.txt").exists(),
            "确认丢弃后工作区应不再有该文件"
        );
        let discard_root = root.join(".keinestamp");
        let found = std::fs::read_dir(&discard_root)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("discard-backup"))
            .any(|e| e.path().join("work_in_progress.txt").is_file());
        assert!(
            found,
            "确认丢弃的文件必须留在 .keinestamp/discard-backup-* 里可找回"
        );
    }

    #[test]
    fn test_restore_failure_preserves_backup() {
        // 注意：临时目录名必须全局唯一（tmp_root 只用 pid 区分进程），
        // 与 test_rollback_failure_restores_dirty 的 "rbfail" 区分开
        let root = tmp_root("rbfail2");
        let hidden = vec![".keinestamp/".to_string()];
        create_repo(&root).unwrap();
        std::fs::write(root.join("a.txt"), "v1").unwrap();
        std::fs::write(root.join("b.txt"), "b1").unwrap();
        let r1 = record(&root, "r1", None, None, &hidden).unwrap();
        std::fs::write(root.join("b.txt"), "B-DIRTY").unwrap();

        rollback(&root, &r1, &hidden, false).unwrap();
        let backup = rollback_backup_dir(&root);
        assert!(backup.join("b.txt").is_file(), "前置：改动已暂存");

        // 备份里把 b.txt 变成目录；工作区 b.txt 是文件 → 还原时 create_dir_all 必失败
        std::fs::remove_file(backup.join("b.txt")).unwrap();
        std::fs::create_dir_all(backup.join("b.txt")).unwrap();
        std::fs::write(backup.join("b.txt").join("x.txt"), "x").unwrap();
        std::fs::write(backup.join("SENTINEL.txt"), "keep me").unwrap();

        let err = undo_rollback(&root, &hidden, None).unwrap_err();
        assert!(
            err.to_string().contains("恢复失败"),
            "还原失败必须报错而不能静默成功，实际: {err}"
        );
        assert!(
            backup.join("SENTINEL.txt").is_file(),
            "还原失败时备份必须完整保留（不能吞错后删备份）"
        );
        assert!(
            crate::timeline::read_marker(&root).unwrap().is_some(),
            "还原失败时不得清除回退 marker"
        );
    }
}
