<script lang="ts">
  import { parseStatus, ruleHidden, findRuleHidden, type StatusFile } from './statusParse'
  import StatusTreeItem from './StatusTreeItem.svelte'
  import { t } from './i18n/index.svelte'
  import { buildFileTree, type FileTreeNode } from './fileTree'
  import { openFolder, addToGitignore, getIgnoreInfo, addSkipWorktree, removeIgnore } from '../api'
  import { isPreviewable } from './preview'

  let {
    statusOutput,
    onRefresh,
    activePath = '',
    selection = null,
    statusError = false,
    statusErrorMsg = '',
    rollbackActive = false,
    trackedFiles = [],
    rollbackChangeFiles = [],
    rollbackDeletedFiles = [],
    rollbackModifiedFiles = [],
    previewMarked = new Set<string>(),
    onSelectionChange = (_sel: string[] | null) => {},
    onDiscardChanges = (_file: string, _state: 'M' | 'D') => {},
    onTogglePreviewMark = (_path: string) => {},
    sidebarCollapsed = false,
    onToggleSidebar = () => {},
    displayPath = '',
    onOpenFolder = (_p: string) => {},
  }: {
    statusOutput: string
    onRefresh: () => void
    activePath?: string
    selection?: string[] | null
    statusError?: boolean
    statusErrorMsg?: string
    rollbackActive?: boolean
    trackedFiles?: string[]
    rollbackChangeFiles?: string[]
    rollbackDeletedFiles?: string[]
    rollbackModifiedFiles?: string[]
    previewMarked?: Set<string>
    onSelectionChange?: (sel: string[] | null) => void
    onDiscardChanges?: (file: string, state: 'M' | 'D') => void
    onTogglePreviewMark?: (path: string) => void
    sidebarCollapsed?: boolean
    onToggleSidebar?: () => void
    displayPath?: string
    onOpenFolder?: (path: string) => void
  } = $props()

  const HIDDEN_PREFIXES = ['.gitignore', '.gitattributes', '.keinestamp']

  function isHiddenPath(p: string): boolean {
    return HIDDEN_PREFIXES.some((h) => p === h || p.startsWith(h + '/'))
  }

  const statusFiles = $derived(
    parseStatus(statusOutput).filter((f) => !isHiddenPath(f.path))
  )
  const statusMap = $derived(Object.fromEntries(statusFiles.map((f) => [f.path, f])) as Record<string, StatusFile>)
  // 默认“全选”不自动包含已删除文件：删除必须显式勾选才会提交，避免误提交没注意到的删除
  const autoSelectedFiles = $derived(statusFiles.filter((f) => f.x !== 'D'))
  // 回退版本改动标记：change_files（检出）+ deleted_files（回退删除，只读）+ modified_files（真修改）
  const rollbackChangeSet = $derived(new Set(rollbackActive ? rollbackChangeFiles : []))
  // 回退删除不再作为只读/自动提交项：文件已从工作区移除，会以普通 D 状态出现在 statusFiles 中，
  // 由用户显式勾选后才提交。
  const rollbackDeletedSet = $derived(new Set<string>())
  const rollbackModifiedSet = $derived(new Set(rollbackActive ? rollbackModifiedFiles : []))
  const visibleFiles = $derived.by(() => {
    const seen = new Set<string>()
    const out: string[] = []
    for (const f of statusFiles) {
      if (!seen.has(f.path)) {
        seen.add(f.path)
        out.push(f.path)
      }
    }
    // 被忽略文件（规则匹配）灰显加入树：匹配真实文件而非规则文本（如 scene.blend 而非 *.blend）
    for (const p of trackedFiles) {
      if (isHiddenPath(p)) continue
      if (seen.has(p)) continue
      if (isIgnored(p)) {
        seen.add(p)
        out.push(p)
      }
    }
    // 回退删除文件已从工作区移除，会以普通 D 状态出现在 statusFiles 中，无需再单独加入
    // 回退检出文件：全部显示（含两版共有的——status 无变化不显示；含被忽略文件——灰色已检出）
    for (const p of rollbackChangeFiles) {
      if (isHiddenPath(p)) continue
      if (seen.has(p)) continue
      seen.add(p)
      out.push(p)
    }
    return out
  })
  const tree = $derived(buildFileTree(visibleFiles))
  // 可见文件中被忽略的数量（灰显条目计数，徽标展示）
  const ignoredVisibleCount = $derived(visibleFiles.filter((p) => isIgnored(p)).length)
  const fileSet = $derived(new Set(statusFiles.map((f) => f.path)))
  const selectionSet = $derived(selection === null ? null : new Set(selection))
  const selectedCount = $derived(
    selection === null ? autoSelectedFiles.length : selection.filter((p) => fileSet.has(p)).length
  )
  const allSelected = $derived(selection === null || selectedCount === autoSelectedFiles.length)
  // 头部计数文案：窄侧栏下会被省略号截断，故同时用作 title（悬停看完整）
  const countText = $derived(
    ignoredVisibleCount > 0
      ? t('gui.statuspanel.countIgnored', {
          selected: selectedCount,
          total: statusFiles.length,
          ignored: ignoredVisibleCount,
        })
      : t('gui.statuspanel.count', { selected: selectedCount, total: statusFiles.length })
  )

  const dirFilesMap = $derived.by(() => {
    const map: Record<string, string[]> = {}
    const walk = (nodes: FileTreeNode[]) => {
      for (const n of nodes) {
        if (n.children.length === 0) continue
        const collected: string[] = []
        const collect = (nn: FileTreeNode) => {
          if (nn.children.length === 0) {
            if (!isIgnored(nn.path)) collected.push(nn.path)
          } else nn.children.forEach(collect)
        }
        collect(n)
        map[n.path] = collected
        walk(n.children)
      }
    }
    walk(tree)
    return map
  })

  const dirAllIgnoredMap = $derived.by(() => {
    const map: Record<string, boolean> = {}
    const walk = (nodes: FileTreeNode[]) => {
      for (const n of nodes) {
        if (n.children.length === 0) continue
        const leaves: string[] = []
        const collect = (nn: FileTreeNode) => {
          if (nn.children.length === 0) leaves.push(nn.path)
          else nn.children.forEach(collect)
        }
        collect(n)
        map[n.path] = leaves.length === 0 || leaves.every((f) => isIgnored(f))
        walk(n.children)
      }
    }
    walk(tree)
    return map
  })

  function dirAllIgnored(path: string): boolean {
    return dirAllIgnoredMap[path] ?? false
  }

  let collapsedDirs = $state<Set<string>>(new Set())
  let userExpanded = $state<Set<string>>(new Set())
  let userCollapsed = $state<Set<string>>(new Set())
  // 记录已经处于“已删除”状态的路径：用于检测“文件刚变成删除”时自动从选择中移除，
  // 避免之前勾选/文件夹勾选残留的删除项在用户不知情时被提交。
  // 注意：必须是非响应式普通变量，否则在 effect 里赋值会无限触发重跑导致 UI 假死。
  let knownDeletedPaths = new Set<string>()

  const autoFoldable = $derived.by(() => {
    const s = new Set<string>()
    for (const d of Object.keys(dirAllIgnoredMap)) {
      if ((dirAllIgnoredMap[d] || isIgnored(d)) && !userExpanded.has(d)) s.add(d)
    }
    return s
  })

  $effect(() => {
    const next = new Set(collapsedDirs)
    let changed = false
    for (const d of autoFoldable) {
      if (!next.has(d)) { next.add(d); changed = true }
    }
    for (const d of collapsedDirs) {
      if (!autoFoldable.has(d) && !userCollapsed.has(d)) { next.delete(d); changed = true }
    }
    if (changed) collapsedDirs = next
  })

  $effect(() => {
    activePath
    collapsedDirs = new Set()
    userExpanded = new Set()
    userCollapsed = new Set()
  })

  function isCollapsed(path: string): boolean {
    return collapsedDirs.has(path)
  }

  function toggleCollapse(path: string) {
    const next = new Set(collapsedDirs)
    const ue = new Set(userExpanded)
    const uc = new Set(userCollapsed)
    if (next.has(path)) {
      next.delete(path)
      ue.add(path)
      uc.delete(path)
    } else {
      next.add(path)
      uc.add(path)
      ue.delete(path)
    }
    collapsedDirs = next
    userExpanded = ue
    userCollapsed = uc
  }

  function isChecked(path: string): boolean {
    if (isIgnored(path)) return selectionSet !== null && selectionSet.has(path)
    const st = statusMap[path]
    // 默认“全选”不自动勾选已删除文件；删除需要用户显式勾选
    if (st?.x === 'D') return selectionSet !== null && selectionSet.has(path)
    return selectionSet === null || selectionSet.has(path)
  }

  function toggleFile(path: string) {
    const base = selection === null
      ? autoSelectedFiles.map((f) => f.path)
      : [...selection]
    const next = base.includes(path)
      ? base.filter((p) => p !== path)
      : [...base, path]
    const allSel =
      autoSelectedFiles.length === next.length &&
      autoSelectedFiles.every((f) => next.includes(f.path))
    onSelectionChange(allSel ? null : next)
  }

  function dirState(node: FileTreeNode): 'all' | 'none' | 'partial' {
    const fs = dirFilesMap[node.path] || []
    if (selection === null) {
      // 默认全选不包含已删除文件：目录里若混有删除，显示为“部分选择”
      const autoFs = fs.filter((p) => statusMap[p]?.x !== 'D')
      if (autoFs.length === 0) return 'none'
      if (autoFs.length === fs.length) return 'all'
      return 'partial'
    }
    let count = 0
    for (const p of fs) if (selection.includes(p)) count++
    if (count === 0) return 'none'
    if (count === fs.length) return 'all'
    return 'partial'
  }

  function toggleDir(node: FileTreeNode) {
    const fs = dirFilesMap[node.path] || []
    const base = selection === null ? autoSelectedFiles.map((f) => f.path) : [...selection]
    const baseSet = new Set(base)
    const allIn = fs.every((p) => baseSet.has(p))
    // 先移除该目录下的所有旧选择（含已删除/不再出现在树中的残留路径），
    // 避免“之前勾过文件夹，后来文件被删除，取消文件夹时残留删除项仍被提交”
    const baseWithoutDir = base.filter(
      (p) => p !== node.path && !p.startsWith(node.path + '/'),
    )
    const next = allIn
      ? baseWithoutDir
      : Array.from(new Set([...baseWithoutDir, node.path, ...fs]))
    const allSel =
      autoSelectedFiles.length === next.length &&
      autoSelectedFiles.every((f) => next.includes(f.path))
    onSelectionChange(allSel ? null : next)
  }

  function selectAll() {
    onSelectionChange(null)
  }

  function selectNone() {
    onSelectionChange([])
  }

  function statusOf(path: string): StatusFile | undefined {
    return statusMap[path]
  }

  let contextMenu = $state<{
    cursorX: number
    cursorY: number
    x?: number
    y?: number
    path: string
    isDir: boolean
  } | null>(null)
  let trackedSet = $state<Set<string>>(new Set())
  let ignoredSet = $state<Set<string>>(new Set())
  let ruleIgnoredSet = $state<Set<string>>(new Set())
  let hiddenCollapsed = $state(true)
  let hiddenInput = $state('')

  // 预设规则（.keinestamp/ 下配置与缓存）不显示在管理列表，但保留在 .loreignore 中
  const PRESET_HIDDEN = new Set(['.keinestamp/.keinestamp.toml', '.keinestamp/web/timeline.json'])
  const userHiddenRules = $derived([...ignoredSet].filter((r) => !PRESET_HIDDEN.has(r)))
  let menuEl = $state<HTMLElement | null>(null)

  function openContextMenu(path: string, isDir: boolean, x: number, y: number) {
    contextMenu = { cursorX: x, cursorY: y, path, isDir }
  }

  $effect(() => {
    const cm = contextMenu
    const el = menuEl
    if (!cm || !el) return
    const w = el.offsetWidth
    const h = el.offsetHeight
    const margin = 8
    const vw = window.innerWidth
    const vh = window.innerHeight
    const px = Math.max(margin, Math.min(cm.cursorX, vw - w - margin))
    const py = Math.max(margin, Math.min(cm.cursorY, vh - h - margin))
    if (cm.x !== px || cm.y !== py) {
      cm.x = px
      cm.y = py
    }
  })

  $effect(() => {
    const path = activePath
    statusOutput
    // 依赖 trackedFiles（全量 walk）：10s 轮询刷新时同步重取后端权威忽略清单
    const allFiles = trackedFiles
    if (!path) {
      trackedSet = new Set()
      ignoredSet = new Set()
      ruleIgnoredSet = new Set()
      return
    }
    // untrack：写 ruleIgnoredSet 不触发本 effect 重跑（避免循环刷屏）
    getIgnoreInfo(path, allFiles)
      .then((info) => {
        if (path !== activePath) return
        trackedSet = new Set(info.tracked)
        ignoredSet = new Set(info.ignored)
        ruleIgnoredSet = new Set(info.rule_ignored)
      })
      .catch(() => {})
  })

  // 当某个文件“刚变成已删除”时，自动把它从当前选择中移除；
  // 用户如果确实要提交删除，需要在该文件变为 D 后重新显式勾选一次。
  $effect(() => {
    const currentDeleted = new Set(statusFiles.filter((f) => f.x === 'D').map((f) => f.path))
    if (selection !== null) {
      const newlyDeleted = [...currentDeleted].filter((p) => !knownDeletedPaths.has(p))
      if (newlyDeleted.length > 0) {
        const next = selection.filter((p) => !newlyDeleted.includes(p))
        if (next.length !== selection.length) {
          onSelectionChange(next)
        }
      }
    }
    knownDeletedPaths = currentDeleted
  })

  function isIgnored(path: string): boolean {
    // 后端权威忽略清单（lore 语义匹配）优先；回退前端规则匹配（异常/旧后端时）
    if (ruleIgnoredSet.has(path)) return true
    if (ruleHidden(path, ignoredSet) || ruleHidden(path, ruleIgnoredSet)) return true
    const parts = path.split('/')
    for (let i = 1; i < parts.length; i++) {
      const prefix = parts.slice(0, i).join('/')
      if (ruleIgnoredSet.has(prefix) || ruleHidden(prefix, ignoredSet) || ruleHidden(prefix, ruleIgnoredSet)) return true
    }
    return false
  }

  function isTracked(path: string): boolean {
    if (trackedSet.has(path)) return true
    const parts = path.split('/')
    for (let i = 1; i < parts.length; i++) {
      if (trackedSet.has(parts.slice(0, i).join('/'))) return true
    }
    return false
  }

  async function refreshIgnoreInfo() {
    if (!activePath) return
    try {
      const files = statusFiles.map((f) => f.path)
      const info = await getIgnoreInfo(activePath, files)
      trackedSet = new Set(info.tracked)
      ignoredSet = new Set(info.ignored)
      ruleIgnoredSet = new Set(info.rule_ignored)
    } catch {}
  }

  async function addHiddenRule() {
    const rule = hiddenInput.trim()
    if (!rule || !activePath) return
    try {
      await addToGitignore(activePath, rule)
      hiddenInput = ''
      await refreshIgnoreInfo()
      onRefresh()
    } catch (e) {
      console.error('add hidden rule failed', e)
    }
  }

  async function removeHiddenRule(rule: string) {
    if (!activePath) return
    try {
      await removeIgnore(activePath, rule)
      await refreshIgnoreInfo()
      onRefresh()
    } catch (e) {
      console.error('remove hidden rule failed', e)
    }
  }

  function closeContextMenu() {
    contextMenu = null
  }

  function handleKeydown(e: KeyboardEvent) {
    if (e.key === 'Escape') closeContextMenu()
  }

  async function menuOpenFolder() {
    const menu = contextMenu
    closeContextMenu()
    if (!menu) return
    const rel = menu.path
    const dir = menu.isDir ? rel : rel.split('/').slice(0, -1).join('/')
    // 统一正斜杠：Linux 下反斜杠是合法文件名字符而非分隔符（与 Sidebar 保持一致）
    const full = activePath ? `${activePath}/${dir}` : ''
    try {
      await openFolder(full)
    } catch (e) {
      console.error('open folder failed', e)
    }
  }

  async function menuCopyPath() {
    const menu = contextMenu
    closeContextMenu()
    if (!menu) return
    const full = activePath ? `${activePath}/${menu.path}` : menu.path
    await navigator.clipboard.writeText(full)
  }

  async function menuCopyName() {
    const menu = contextMenu
    closeContextMenu()
    if (!menu) return
    const name = menu.path.split('/').pop() || menu.path
    await navigator.clipboard.writeText(name)
  }

  /** 取消更改（git restore）仅对已修改/已删除（M/D）的文件显示；staged/untracked 不在范围 */
  function canDiscard(path: string): boolean {
    const st = statusOf(path)
    return !!st && (st.x === 'M' || st.x === 'D')
  }

  function menuDiscardChanges() {
    const menu = contextMenu
    closeContextMenu()
    if (!menu || menu.isDir) return
    const st = statusOf(menu.path)
    if (!st || (st.x !== 'M' && st.x !== 'D')) return
    onDiscardChanges(menu.path, st.x === 'M' ? 'M' : 'D')
  }

  async function menuIgnore(kind: 'file' | 'ext' | 'dir') {
    const menu = contextMenu
    closeContextMenu()
    if (!menu) return
    let rule: string
    if (kind === 'dir') {
      rule = `${menu.path}/`
    } else if (kind === 'ext') {
      const name = menu.path.split('/').pop() || ''
      const dot = name.lastIndexOf('.')
      const ext = dot >= 0 ? name.slice(dot + 1) : ''
      rule = `*.${ext}`
    } else {
      rule = menu.path
    }
    try {
      if (kind === 'file' && isTracked(menu.path)) {
        await addSkipWorktree(activePath, menu.path)
      } else {
        await addToGitignore(activePath, rule)
      }
      await refreshIgnoreInfo()
      onRefresh()
    } catch (e) {
      console.error('add ignore failed', e)
    }
  }

  function menuTogglePreviewMark() {
    const menu = contextMenu
    closeContextMenu()
    if (!menu || menu.isDir || !isPreviewable(menu.path)) return
    onTogglePreviewMark(menu.path)
  }

  async function menuUnignore() {
    const menu = contextMenu
    closeContextMenu()
    if (!menu) return
    // 删除命中的规则（路径 → 规则文本：scene.blend → *.blend），而非传路径本身
    const rule =
      findRuleHidden(menu.path, ignoredSet) ||
      findRuleHidden(menu.path, ruleIgnoredSet) ||
      (menu.isDir ? `${menu.path}/` : menu.path)
    try {
      await removeIgnore(activePath, rule)
      await refreshIgnoreInfo()
      onRefresh()
    } catch (e) {
      console.error('remove ignore failed', e)
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

<div class="status-panel">
  <div class="sp-header">
    <button class="sp-icon-btn" onclick={onToggleSidebar} title={sidebarCollapsed ? t('gui.statuspanel.expandSidebar') : t('gui.statuspanel.collapseSidebar')}>
      {#if sidebarCollapsed}
        <svg viewBox="0 0 16 16" width="13" height="13" fill="currentColor"><path d="M6 3l5 5-5 5V3z"/></svg>
      {:else}
        <svg viewBox="0 0 16 16" width="13" height="13" fill="currentColor"><path d="M3 6l5 5 5-5H3z"/></svg>
      {/if}
    </button>
    {#if displayPath}
      <span class="sp-crumb" title={displayPath}>{displayPath}</span>
      <button class="sp-icon-btn" onclick={() => onOpenFolder(activePath)} title={t('gui.statuspanel.openInExplorer')}>
        <svg viewBox="0 0 16 16" width="13" height="13" fill="currentColor">
          <path d="M1.5 2.5a1 1 0 0 1 1-1h3.672a1 1 0 0 1 .707.293l.828.828A1 1 0 0 0 8.414 3H13.5a1 1 0 0 1 1 1v1.5H1.5V2.5Z"/>
          <path d="M1.5 6h13l-1.41 5.44a1 1 0 0 1-.97.81H3.88a1 1 0 0 1-.97-.81L1.5 6Z"/>
        </svg>
      </button>
      <span class="sp-divider"></span>
    {/if}
    <span class="sp-title">{t('gui.statuspanel.title')}</span>
    <span class="sp-count" title={countText}>{countText}</span>
    <div class="sp-spacer"></div>
    {#if !allSelected}
      <button class="sp-select-all" onclick={selectAll} title={t('gui.statuspanel.selectAllTitle')}>{t('gui.statuspanel.selectAll')}</button>
    {/if}
    {#if selectedCount > 0}
      <button class="sp-select-all" onclick={selectNone} title={t('gui.statuspanel.selectNoneTitle')}>{t('gui.statuspanel.selectNone')}</button>
    {/if}
    <button class="sp-refresh sp-icon-btn" onclick={onRefresh} title={t('gui.statuspanel.refreshTitle')}>
      <svg viewBox="0 0 16 16" width="13" height="13" fill="currentColor"><path d="M8 3a5 5 0 014.546 2.916.5.5 0 01-.908.417A4 4 0 108 11.5a4.002 4.002 0 003.392-1.87.5.5 0 11.854.52A5 5 0 113 8a5 5 0 015-5z"/><path d="M11.5 3.5A.5.5 0 0112 4v2.5a.5.5 0 01-.5.5H9a.5.5 0 010-1h1.802A4.003 4.003 0 004 8a.5.5 0 01-1 0 5 5 0 015-5 .5.5 0 01.5.5z"/></svg>
    </button>
  </div>

  {#if visibleFiles.length === 0}
    <!-- 空态判定基于实际可见内容（visibleFiles = status 变更 + 灰显忽略文件 + 回退检出）：
         ① 只有被忽略文件的工作区 → visibleFiles 非空 → 走下方列表灰显展示（忽略文件不隐藏）；
         ② 干净/仅空目录（lore 目录行已被后端过滤）→ 显示提示而非空白列表 -->
    <div class="sp-empty">
      <div class="sp-empty-icon"><svg viewBox="0 0 16 16" width="28" height="28" fill="currentColor" opacity="0.5"><path d="M13.854 3.646a.5.5 0 010 .708l-7 7a.5.5 0 01-.708 0l-3.5-3.5a.5.5 0 11.708-.708L6.5 10.293l6.646-6.647a.5.5 0 01.708 0z"/></svg></div>
      {#if statusError}
        <div>{t('gui.statuspanel.loadFailed')}</div>
        {statusErrorMsg || t('gui.statuspanel.errorHint')}
      {:else}
        <div>{t('gui.statuspanel.clean')}</div>
      {/if}
    </div>
  {:else}
    <!-- svelte-ignore a11y_no_static_element_interactions -->
    <div class="sp-list" oncontextmenu={(e) => e.preventDefault()}>
      {#if statusFiles.length === 0 && ignoredVisibleCount === visibleFiles.length && visibleFiles.length > 0}
        <div class="sp-ignored-only-hint">{t('gui.statuspanel.ignoredOnly')}</div>
      {/if}
      {#each tree as node (node.path)}
        <StatusTreeItem
          {node}
          depth={0}
          {statusOf}
          {isChecked}
          {dirState}
          onToggleFile={toggleFile}
          onToggleDir={toggleDir}
          {isCollapsed}
          onToggleCollapse={toggleCollapse}
          onContextMenu={openContextMenu}
          ignored={isIgnored(node.path)}
          isIgnoredFn={isIgnored}
          dirAllIgnoredFn={dirAllIgnored}
          rollbackChangeSet={rollbackChangeSet}
          rollbackDeletedSet={rollbackDeletedSet}
          rollbackModifiedSet={rollbackModifiedSet}
          previewMarkedSet={previewMarked}
        />
      {/each}
    </div>
  {/if}

  <!-- 忽略文件/格式管理（默认折叠；规则存项目级 .loreignore，随仓库历史；手动输入规则） -->
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div class="sp-hidden-block">
    <div
      class="sp-hidden-header"
      onclick={() => (hiddenCollapsed = !hiddenCollapsed)}
      title={t('gui.statuspanel.ignoreTitle')}
    >
      <span class="sp-hidden-caret">{hiddenCollapsed ? '▸' : '▾'}</span>
      <span>{t('gui.statuspanel.ignoreLabel')}</span>
      {#if userHiddenRules.length > 0}
        <span class="sp-hidden-count">{userHiddenRules.length}</span>
      {/if}
    </div>
    {#if !hiddenCollapsed}
      <div class="sp-hidden-body">
        <span class="sp-hidden-hint">{t('gui.statuspanel.ignoreHint')}</span>
        <div class="sp-hidden-list">
          {#each userHiddenRules as rule}
            <div class="sp-hidden-row">
              <span class="sp-hidden-rule" title={rule}>{rule}</span>
              <button class="sp-hidden-del" title={t('gui.statuspanel.removeHidden')} onclick={() => removeHiddenRule(rule)}>×</button>
            </div>
          {/each}
          {#if userHiddenRules.length === 0}
            <span class="sp-hidden-empty">{t('gui.statuspanel.hiddenEmpty')}</span>
          {/if}
        </div>
        <div class="sp-hidden-input-row">
          <input
            type="text"
            bind:value={hiddenInput}
            placeholder={t('gui.statuspanel.hiddenPlaceholder')}
            onkeydown={(e) => { if (e.key === 'Enter') addHiddenRule() }}
          />
          <button onclick={addHiddenRule} disabled={!hiddenInput.trim()}>{t('common.add')}</button>
        </div>
      </div>
    {/if}
  </div>

  {#if contextMenu}
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div class="ctx-backdrop" onclick={closeContextMenu} oncontextmenu={(e) => { e.preventDefault(); closeContextMenu() }}></div>
    <div class="ctx-menu" bind:this={menuEl} style="left: {contextMenu.x ?? contextMenu.cursorX}px; top: {contextMenu.y ?? contextMenu.cursorY}px">
      <button onclick={menuOpenFolder}>{t('gui.sidebar.openFolder')}</button>
      <button onclick={menuCopyPath}>{t('gui.sidebar.copyPath')}</button>
      <button onclick={menuCopyName}>{t('gui.sidebar.copyName')}</button>
      {#if !contextMenu.isDir && isPreviewable(contextMenu.path)}
        <button onclick={menuTogglePreviewMark}>
          {previewMarked.has(contextMenu.path) ? t('gui.statuspanel.previewOff') : t('gui.statuspanel.previewOn')}
        </button>
      {/if}
      {#if canDiscard(contextMenu.path)}
        <button class="ctx-danger" onclick={menuDiscardChanges} title={t('gui.statuspanel.discardTitle')}>{t('gui.statuspanel.discard')}</button>
      {/if}
      <div class="ctx-sep"></div>
      {#if isIgnored(contextMenu.path)}
        <button onclick={menuUnignore}>{t('gui.statuspanel.unignore')}</button>
      {:else if contextMenu.isDir}
        <button onclick={() => menuIgnore('dir')}>{t('gui.statuspanel.ignoreDir')}</button>
      {:else if isTracked(contextMenu.path)}
        <button onclick={() => menuIgnore('file')} title={t('gui.statuspanel.ignoreFileTitle')}>{t('gui.statuspanel.ignoreFile')}</button>
      {:else}
        <button onclick={() => menuIgnore('file')}>{t('gui.statuspanel.ignoreFile')}</button>
        <button onclick={() => menuIgnore('ext')}>{t('gui.statuspanel.ignoreExt')}</button>
      {/if}
    </div>
  {/if}
</div>

<style>
  .status-panel {
    display: flex;
    flex-direction: column;
    height: 100%;
  }
  .sp-header {
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 6px 10px;
    border-bottom: 1px solid var(--border);
    flex-shrink: 0;
    min-height: 34px;
    /* 侧栏变窄时禁止换行：否则「变更」竖排、计数被折成两行（挤成 3 行高） */
    flex-wrap: nowrap;
    min-width: 0;
    overflow: hidden;
  }
  .sp-icon-btn {
    background: none;
    border: none;
    padding: 3px 5px;
    cursor: pointer;
    color: var(--text-dim);
    border-radius: var(--radius-sm);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    transition: background 0.12s, color 0.12s;
  }
  .sp-icon-btn:hover {
    background: var(--surface2);
    color: var(--accent);
  }
  .sp-crumb {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 11.5px;
    color: var(--text-dim);
    max-width: 40%;
  }
  .sp-divider {
    width: 1px;
    height: 14px;
    background: var(--border);
    flex-shrink: 0;
  }
  .sp-title {
    font-size: 12px;
    font-weight: 650;
    /* 「变更」不允许被压缩换行（窄侧栏会变成两行竖排） */
    white-space: nowrap;
    flex-shrink: 0;
  }
  .sp-count {
    font-size: 10.5px;
    color: var(--text-dim);
    background: var(--surface2);
    padding: 0 7px;
    border-radius: 8px;
    line-height: 1.7;
    /* 计数优先保持单行，空间不足时省略而不是折行 */
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    flex: 0 1 auto;
    min-width: 0;
  }
  .sp-spacer { flex: 1; min-width: 0; }
  .sp-select-all {
    background: none;
    border: 1px solid var(--border-strong);
    color: var(--text-dim);
    font-size: 10.5px;
    padding: 1px 7px;
    border-radius: var(--radius-sm);
    cursor: pointer;
    transition: color 0.12s, border-color 0.12s, background 0.12s;
    /* 「全选/全不选」按钮不换行、不被压缩（否则窄侧栏竖排） */
    white-space: nowrap;
    flex-shrink: 0;
  }
  .sp-select-all:hover {
    color: var(--accent);
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .sp-refresh {
    background: none;
    border: none;
    padding: 3px 5px;
    cursor: pointer;
    color: var(--text-dim);
    border-radius: var(--radius-sm);
    display: inline-flex;
    align-items: center;
    transition: background 0.12s, color 0.12s;
  }
  .sp-refresh:hover { background: var(--surface2); color: var(--accent); }  .sp-empty {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    flex: 1;
    gap: 8px;
    color: var(--text-dim);
    font-size: 12.5px;
  }
  .sp-empty-icon { font-size: 28px; opacity: 0.5; }
  .sp-ignored-only-hint {
    font-size: 10px;
    color: var(--text-dim);
    padding: 2px 8px 6px;
  }
  .sp-list {
    flex: 1;
    overflow-y: auto;
    padding: 4px 6px;
  }
  :global(.sp-item) {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 2.5px 6px;
    margin-bottom: 1px;
    font-size: 12.5px;
    line-height: 1.3;
    border-radius: var(--radius-sm);
    transition: background 0.1s var(--ease);
  }
  :global(.sp-item:hover) { background: var(--surface); }
  :global(.sp-item.sp-dir) { cursor: pointer; }
  /* 整行状态着色：回退改动/已修改=黄、新增=绿、回退删除/已删除=红、未跟踪=灰（hover 加深覆盖默认） */
  :global(.sp-item.sp-st-m) { background: color-mix(in srgb, var(--warning) 13%, transparent); }
  :global(.sp-item.sp-st-m:hover) { background: color-mix(in srgb, var(--warning) 24%, transparent); }
  :global(.sp-item.sp-st-a) { background: color-mix(in srgb, var(--success) 11%, transparent); }
  :global(.sp-item.sp-st-a:hover) { background: color-mix(in srgb, var(--success) 21%, transparent); }
  :global(.sp-item.sp-st-d) { background: color-mix(in srgb, var(--error) 10%, transparent); }
  :global(.sp-item.sp-st-d:hover) { background: color-mix(in srgb, var(--error) 20%, transparent); }
  :global(.sp-item.sp-st-u) { background: color-mix(in srgb, var(--text-dim) 9%, transparent); }
  :global(.sp-item.sp-st-u:hover) { background: color-mix(in srgb, var(--text-dim) 16%, transparent); }
  :global(.sp-check) {
    width: 16px;
    height: 16px;
    margin: 0;
    padding: 0;
    cursor: pointer;
    flex-shrink: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    background: var(--surface);
    border: 1.5px solid color-mix(in srgb, var(--text-dim) 62%, var(--border-strong));
    border-radius: 4px;
    color: transparent;
    box-sizing: border-box;
    transition: background-color var(--dur-fast) var(--ease), border-color var(--dur-fast) var(--ease),
      box-shadow var(--dur-fast) var(--ease), transform var(--dur-fast) var(--ease);
  }
  :global(.sp-check svg) {
    width: 11px;
    height: 11px;
    display: block;
    pointer-events: none;
  }
  :global(.sp-check:hover:not(:disabled)) {
    border-color: var(--accent);
    background: color-mix(in srgb, var(--accent) 8%, var(--surface));
  }
  :global(.sp-check.checked),
  :global(.sp-check.mixed) {
    border-color: var(--accent-fill);
    background: var(--accent-fill);
    color: #fff;
  }
  :global(.sp-check.checked:hover:not(:disabled)),
  :global(.sp-check.mixed:hover:not(:disabled)),
  :global(.sp-check.checked:active:not(:disabled)),
  :global(.sp-check.mixed:active:not(:disabled)) {
    background: var(--accent-fill-hover);
    border-color: var(--accent-fill-hover);
  }
  :global(.sp-check:active:not(:disabled)) { transform: scale(0.92); }
  :global(.sp-check:focus-visible) {
    outline: none;
    box-shadow: var(--ring);
  }
  :global(.sp-check:disabled) {
    cursor: not-allowed;
    opacity: 0.8;
    background: var(--surface2);
    border-color: color-mix(in srgb, var(--text-dim) 55%, var(--border-strong));
    color: var(--text-dim);
  }
  :global(.sp-check.checked:disabled),
  :global(.sp-check.mixed:disabled) {
    background: var(--accent-fill);
    border-color: var(--accent-fill);
    color: #fff;
  }
  :global(.sp-icon) { font-size: 12px; width: 16px; text-align: center; flex-shrink: 0; }
  :global(.sp-file-icon) { font-size: 12px; width: 16px; text-align: center; flex-shrink: 0; }
  :global(.sp-ext-badge) {
    font-size: 8.5px;
    font-weight: 700;
    background: var(--tint-soft);
    padding: 0 5px;
    border-radius: 3px;
    color: var(--tint);
    flex-shrink: 0;
    letter-spacing: 0.3px;
    text-transform: uppercase;
    line-height: 1.8;
  }
  :global(.sp-path) {
    flex: 1;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--mono);
    font-size: 11.5px;
  }
  :global(.sp-badges) {
    display: flex;
    align-items: center;
    gap: 4px;
    flex-shrink: 0;
  }
  :global(.sp-badge) {
    font-size: 9.5px;
    font-weight: 600;
    text-transform: uppercase;
    padding: 0 5px;
    border-radius: 3px;
    white-space: nowrap;
    line-height: 1.7;
  }
  :global(.sp-badge.sp-badge-rb) {
    background: color-mix(in srgb, var(--warning) 20%, transparent);
    color: var(--warning);
  }
  :global(.sp-badge.sp-badge-rbd) {
    background: color-mix(in srgb, var(--error) 14%, transparent);
    color: var(--error);
  }
  .ctx-backdrop {
    position: fixed;
    inset: 0;
    z-index: 90;
  }
  .ctx-menu {
    position: fixed;
    z-index: 91;
    min-width: 150px;
    max-height: calc(100vh - 16px);
    overflow-y: auto;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    box-shadow: var(--shadow-lg);
    padding: 4px;
    font-size: 12px;
    animation: ctx-in 0.1s var(--ease);
  }
  @keyframes ctx-in {
    from { opacity: 0; transform: scale(0.98) translateY(-2px); }
    to { opacity: 1; transform: scale(1) translateY(0); }
  }
  .ctx-menu button {
    display: block;
    width: 100%;
    text-align: left;
    padding: 5px 9px;
    background: none;
    border: none;
    border-radius: 4px;
    color: var(--text);
    cursor: pointer;
    font-size: 12px;
    transition: background 0.1s var(--ease), color 0.1s var(--ease);
  }
  .ctx-menu button:hover {
    background: var(--surface2);
    color: var(--accent);
  }
  /* 危险操作菜单项（取消更改）：常态红字，hover 浅红底（覆盖默认 hover 变 accent） */
  .ctx-menu button.ctx-danger {
    color: var(--error);
  }
  .ctx-menu button.ctx-danger:hover {
    background: color-mix(in srgb, var(--error) 12%, transparent);
    color: var(--error);
  }
  .ctx-menu button:disabled {
    opacity: 0.4;
    cursor: not-allowed;
    pointer-events: none;
  }
  .ctx-sep {
    height: 1px;
    background: var(--border);
    margin: 4px 6px;
  }
  .sp-hidden-block {
    border-top: 1px solid var(--border);
    flex-shrink: 0;
    background: var(--surface);
  }
  .sp-hidden-header {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 5px 10px;
    font-size: 11px;
    font-weight: 600;
    color: var(--text-dim);
    cursor: pointer;
    user-select: none;
    transition: color 0.1s;
  }
  .sp-hidden-header:hover {
    color: var(--accent);
  }
  .sp-hidden-caret {
    font-size: 9px;
  }
  .sp-hidden-count {
    font-size: 9.5px;
    padding: 0 6px;
    border-radius: 8px;
    background: var(--surface2);
    color: var(--text-dim);
    line-height: 1.7;
  }
  .sp-hidden-body {
    padding: 0 10px 8px;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .sp-hidden-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
    max-height: 140px;
    overflow-y: auto;
  }
  .sp-hidden-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 2px 7px;
    background: var(--surface2);
    border-radius: 4px;
    font-size: 11px;
  }
  .sp-hidden-rule {
    font-family: var(--mono, monospace);
    color: var(--text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .sp-hidden-del {
    border: none;
    background: none;
    color: var(--text-dim);
    font-size: 13px;
    cursor: pointer;
    padding: 0 3px;
    line-height: 1;
  }
  .sp-hidden-del:hover {
    color: var(--error);
  }
  .sp-hidden-empty {
    font-size: 11px;
    color: var(--text-dim);
    padding: 2px 0;
  }
  .sp-hidden-hint {
    font-size: 10px;
    color: var(--text-dim);
  }
  .sp-hidden-input-row {
    display: flex;
    gap: 5px;
  }
  .sp-hidden-input-row input {
    flex: 1;
    min-width: 0;
    font-size: 11px;
    padding: 2px 7px;
    border-radius: var(--radius-sm);
    background: var(--surface);
  }
  .sp-hidden-input-row button {
    font-size: 11px;
    padding: 2px 9px;
    border-radius: var(--radius-sm);
    cursor: pointer;
    white-space: nowrap;
  }
  .sp-hidden-input-row button:hover:not(:disabled) {
    border-color: var(--accent);
    color: var(--accent);
    background: var(--accent-soft);
  }
  .sp-hidden-input-row button:disabled {
    opacity: 0.4;
    cursor: default;
  }
</style>
