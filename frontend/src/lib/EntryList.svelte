<script lang="ts">
  import DirTree from './DirTree.svelte'
  import type { PreviewFile, TimelineEntry } from '../types'
  import { setEntryMilestone, setEntryPreview, setEntryPreviewFile, updateConfig, compareEntries, type FileDiff, type TagGroup } from '../api'
  import { previewTypeOf } from './preview'
  import { t } from './i18n/index.svelte'
  import { resolveTagCategory, tagCategoryLabel, tagColor } from './tags'

  let {
    entries,
    selectedId,
    activePath = '',
    onSelect,
    accessToken = '',
    onTokenChange,
    siteName = '',
    siteLocked = false,
    onSiteNameChange = async (_val: string) => false,
    onOpenSite = () => {},
    onOpenLocalView = () => {},
    onMilestoneChange = async () => {},
    onPreviewChange = async () => {},
    rollbackPoint = null,
    onExportEntry = (entry: TimelineEntry) => {},
    onRollback = (entry: TimelineEntry) => {},
    rollbackBusy = false,
    tagGroups = [] as TagGroup[],
  }: {
    entries: TimelineEntry[]
    selectedId: string
    activePath?: string
    onSelect: (id: string) => void
    accessToken?: string
    onTokenChange?: (val: string) => void
    siteName?: string
    siteLocked?: boolean
    onSiteNameChange?: (val: string) => Promise<boolean>
    onOpenSite?: () => void
    onOpenLocalView?: () => void
    onMilestoneChange?: () => Promise<void>
    onPreviewChange?: () => Promise<void>
    rollbackPoint?: string | null
    onExportEntry?: (entry: TimelineEntry) => void
    onRollback?: (entry: TimelineEntry) => void
    rollbackBusy?: boolean
    /** 项目配置的流程（用于筛选与显示名称；空时按旧版内置名称显示） */
    tagGroups?: TagGroup[]
  } = $props()

  let milestoneBusy = $state('')

  async function toggleMilestone(entry: TimelineEntry) {
    if (!activePath || milestoneBusy) return
    milestoneBusy = entry.id
    try {
      await setEntryMilestone(activePath, entry.id, !entry.milestone)
      await onMilestoneChange()
    } catch { /* ignore */ }
    milestoneBusy = ''
  }

  let previewBusy = $state('')

  function previewLabel(entry: TimelineEntry): string {
    if (entry.previews && entry.previews.length > 0) {
      return previewLabelForKind(entry.previews[0].type)
    }
    const t = entry.preview_type || ''
    if (t === 'image') return 'Image'
    if (t === 'video') return 'Video'
    const p = (entry.preview || '').toLowerCase()
    if ([
      '.png', '.jpg', '.jpeg', '.webp', '.tga', '.exr', '.psd', '.kra', '.sai', '.clip',
    ].some((e) => p.endsWith(e))) return 'Image'
    if (['.mp4', '.mov', '.webm', '.prproj', '.aep', '.drp'].some((e) => p.endsWith(e))) return 'Video'
    return 'Model'
  }

  function previewLabelForKind(kind: string): string {
    if (kind === 'image') return 'Image'
    if (kind === 'video') return 'Video'
    return 'Model'
  }

  function inferLegacyPreviewKind(entry: TimelineEntry): string {
    const p = (entry.preview || '').replace(/^\.\//, '').toLowerCase()
    if (p.startsWith('previews_video/')) return 'video'
    if (p.startsWith('previews_image/')) return 'image'
    if (p.startsWith('previews_glb/')) return 'glb'
    for (const f of entry.files) {
      const k = previewTypeOf(f)
      if (k === 'video') return 'video'
    }
    for (const f of entry.files) {
      const k = previewTypeOf(f)
      if (k === 'image') return 'image'
    }
    return previewTypeOf(entry.preview)
  }

  function previewsOf(entry: TimelineEntry): PreviewFile[] {
    if (entry.previews && entry.previews.length > 0) {
      return entry.previews
    }
    if (entry.preview) {
      const kind = entry.preview_type || inferLegacyPreviewKind(entry)
      return [{
        file: entry.files[0] || '',
        path: entry.preview,
        type: kind,
        enabled: entry.preview_enabled !== false,
      }]
    }
    return []
  }

  async function togglePreviewFile(entry: TimelineEntry, preview: PreviewFile) {
    if (!activePath || previewBusy) return
    previewBusy = entry.id + ':' + preview.path
    try {
      await setEntryPreviewFile(activePath, entry.id, preview.path, preview.enabled === false)
      await onPreviewChange()
    } catch { /* ignore */ }
    previewBusy = ''
  }

  async function togglePreview(entry: TimelineEntry) {
    if (!activePath || previewBusy || !entry.preview) return
    previewBusy = entry.id
    try {
      // 目标状态 = 当前状态取反（当前开启 → 关闭；当前关闭 → 开启）
      await setEntryPreview(activePath, entry.id, entry.preview_enabled === false)
      await onPreviewChange()
    } catch { /* ignore */ }
    previewBusy = ''
  }

  let ctxMenu = $state<{ x: number; y: number; entry: TimelineEntry } | null>(null)
  let compareResult = $state<{ title: string; diffs: FileDiff[] } | null>(null)

  function openCtx(e: MouseEvent, entry: TimelineEntry) {
    e.preventDefault()
    e.stopPropagation()
    ctxMenu = { x: e.clientX, y: e.clientY, entry }
  }

  function closeCtx() {
    ctxMenu = null
  }

  function ctxExport() {
    const m = ctxMenu
    closeCtx()
    if (m) onExportEntry(m.entry)
  }

  function ctxRollback() {
    const m = ctxMenu
    closeCtx()
    if (m) onRollback(m.entry)
  }

  async function ctxCompare() {
    const m = ctxMenu
    closeCtx()
    if (!m || !activePath) return
    const idx = entries.findIndex((e) => e.id === m.entry.id)
    const other = entries[idx + 1]
    if (!other) return
    try {
      const diffs = await compareEntries(activePath, m.entry.id, other.id)
      compareResult = { title: `${m.entry.message} ↔ ${other.message}`, diffs }
    } catch (e) {
      console.error('compare failed', e)
    }
  }

  function ctxTogglePreview() {
    const m = ctxMenu
    closeCtx()
    if (m && m.entry.preview) togglePreview(m.entry)
  }

  const ctxRollbackDisabled = $derived(rollbackBusy || (ctxMenu ? isEntryDimmed(ctxMenu.entry) : false))

  // 只有当前选中回退的记录（superseded_point = X）灰显不可回退；其余记录（含 X 之后、被顶替出主线的）均可回退。
  function isEntryDimmed(entry: TimelineEntry): boolean {
    return !!rollbackPoint && entry.id === rollbackPoint
  }

  let editingToken = $state(false)
  let tokenInput = $state('')
  let tokenSaving = $state(false)
  let copyFeedback = $state(false)
  let siteInput = $state('')
  let siteSaving = $state(false)

  $effect(() => { tokenInput = accessToken })
  $effect(() => { siteInput = siteName })

  let siteDirty = $derived(siteInput !== siteName)

  async function saveSiteName() {
    if (!activePath || !siteDirty) return
    siteSaving = true
    try {
      const ok = await onSiteNameChange(siteInput.trim())
      if (ok) siteInput = siteInput.trim()
    } catch { /* ignore */ }
    siteSaving = false
  }

  let isDirty = $derived(tokenInput !== accessToken)

  function generateToken(): string {
    const bytes = new Uint8Array(16)
    crypto.getRandomValues(bytes)
    return Array.from(bytes).map(b => b.toString(16).padStart(2, '0')).join('')
  }

  async function saveToken() {
    if (!activePath || !isDirty) return
    tokenSaving = true
    const val = tokenInput.trim()
    try {
      await updateConfig(activePath, 'access_token', val || null)
      tokenInput = val
      if (onTokenChange) onTokenChange(val)
      editingToken = false
    } catch {
      /* ignore */
    }
    tokenSaving = false
  }

  function handleGenToken() {
    tokenInput = generateToken()
  }

  async function copyToken() {
    if (!accessToken) return
    try {
      await navigator.clipboard.writeText(accessToken)
      copyFeedback = true
      setTimeout(() => copyFeedback = false, 1500)
    } catch { /* ignore */ }
  }

  let expandedSections = $state<Record<string, Record<string, boolean>>>({})
  let searchText = $state('')
  let filterCategory = $state('')

  function hasSection(entryId: string, section: string): boolean {
    const e = entries.find(x => x.id === entryId)
    if (section === 'model' && e && e.files.some(f => f.endsWith('.blend'))) return expandedSections[entryId]?.[section] ?? true
    return expandedSections[entryId]?.[section] ?? false
  }

  function toggleSection(entryId: string, section: string) {
    const next = { ...expandedSections }
    if (!next[entryId]) next[entryId] = {}
    next[entryId] = { ...next[entryId], [section]: !next[entryId][section] }
    expandedSections = next
  }

  function statusIcon(s: string): string {
    if (s === 'A') return '+'
    if (s === 'D') return '−'
    if (s === 'M') return '~'
    return '·'
  }
  function statusClass(s: string): string {
    if (s === 'A') return 'st-add'
    if (s === 'D') return 'st-del'
    if (s === 'M') return 'st-mod'
    return ''
  }

  interface GroupedEntry {
    entry: TimelineEntry
    showGroup: boolean
    groupLabel: string
    groupColor: string
  }

  // 流程显示名：配置里有就用配置名称，旧记录走兼容名称（modeling → Blender）
  function categoryLabel(category?: string | null): string {
    return tagCategoryLabel(category, tagGroups)
  }

  // 筛选下拉：当前配置的流程 + 记录里出现但已无配置的历史分类（保证旧记录仍可筛选）
  const categoryOptions = $derived.by(() => {
    const options = tagGroups.map((g) => ({ id: g.id, label: g.label }))
    for (const entry of entries) {
      const raw = entry.tag_category
      if (!raw) continue
      const resolved = resolveTagCategory(raw)
      if (!options.some((o) => o.id === resolved)) {
        options.push({ id: resolved, label: categoryLabel(raw) })
      }
    }
    return options
  })

  // 设置里改过流程后，若当前筛选值已不存在则回到「全部流程」
  $effect(() => {
    if (filterCategory && !categoryOptions.some((o) => o.id === filterCategory)) filterCategory = ''
  })

  function matchesCategory(entryCategory: string | null | undefined, filter: string): boolean {
    if (!entryCategory) return false
    if (entryCategory === filter) return true
    return resolveTagCategory(entryCategory) === resolveTagCategory(filter)
  }

  let filteredEntries = $derived(
    entries.filter((e) => {
      const q = searchText.trim().toLowerCase()
      if (q) {
        const hay = [e.message, e.tag || '', ...(e.tags || []), e.tag_category || '', categoryLabel(e.tag_category), ...e.files]
          .join(' ')
          .toLowerCase()
        if (!hay.includes(q)) return false
      }
      if (filterCategory && !matchesCategory(e.tag_category, filterCategory)) return false
      return true
    }),
  )

  let grouped = $derived.by(() => {
    const result: GroupedEntry[] = []
    let lastTag: string | null | undefined = undefined
    for (const entry of filteredEntries) {
      if (entry.superseded) {
        // 被顶替记录：不参与 tag 分组，折叠组由模板按连续段渲染
        result.push({ entry, showGroup: false, groupLabel: '', groupColor: '' })
        continue
      }
      const entryTag = entry.tag || null
      const showGroup = entryTag !== lastTag
      lastTag = entryTag
      result.push({
        entry,
        showGroup,
        groupLabel: entryTag || t('gui.entrylist.other'),
        groupColor: entryTag ? tagColor(entryTag) : '#6c7086',
      })
    }
    return result
  })

  // 被顶替记录折叠组（默认折叠）
  // 每个**连续段**独立展开：标题里的 (n) 是该段内的条数，若共用开关，
  // 点开「(3)」会把另外几段（本例共 6 段）一起展开，数字与内容对不上。
  let supersededExpanded = $state<string[]>([])
  // 折叠组标题的「被顶替记录 (n)」只显示**该连续段内**的数量：
  // 用全局总数会在每个段都显示同一个大数字（实际分布 3/1/2/1/1/1 却每处都写 9）。
  const supersededGroupAt = $derived.by(() => {
    const info = new Array<{ key: string; count: number } | null>(grouped.length).fill(null)
    let i = 0
    while (i < grouped.length) {
      if (!grouped[i].entry.superseded) {
        i++
        continue
      }
      let run = 0
      while (i + run < grouped.length && grouped[i + run].entry.superseded) run++
      const key = grouped[i].entry.id
      for (let k = 0; k < run; k++) info[i + k] = { key, count: run }
      i += run
    }
    return info
  })
  const isSupersededExpanded = (key: string) => supersededExpanded.includes(key)
  function toggleSuperseded(key: string) {
    supersededExpanded = isSupersededExpanded(key)
      ? supersededExpanded.filter((k) => k !== key)
      : [...supersededExpanded, key]
  }
</script>

<div class="entries">
  <div class="entries-toolbar">
    <span class="tl-title">{t('gui.entrylist.title')}</span>
    <input type="search" placeholder={t('gui.entrylist.searchPlaceholder')} bind:value={searchText} />
    <select bind:value={filterCategory} title={t('gui.entrylist.filterTitle')}>
      <option value="">{t('gui.entrylist.allWorkflows')}</option>
      {#each categoryOptions as g (g.id)}
        <option value={g.id}>{g.label}</option>
      {/each}
    </select>
    <button class="tl-local-btn" onclick={onOpenLocalView} title={t('gui.entrylist.openLocalTitle')}>
      <svg viewBox="0 0 16 16" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"><circle cx="8" cy="8" r="6"/><path d="M2 8h12M8 2c1.8 1.8 2.7 3.8 2.7 6S9.8 12.2 8 14M8 2c-1.8 1.8-2.7 3.8-2.7 6s.9 4.2 2.7 6"/></svg>
    </button>
  </div>
  <div class="entries-scroll">
    {#if filteredEntries.length === 0}
      <div class="empty-state">
        <div class="big"><svg viewBox="0 0 24 24" width="32" height="32" fill="currentColor" opacity="0.3"><path d="M12 2a10 10 0 100 20 10 10 0 000-20zm0 2a8 8 0 110 16 8 8 0 010-16zm-1 2v6.586l4.707 4.707 1.414-1.414L13 11.586V6h-2z"/></svg></div>
        <div>{entries.length === 0 ? t('gui.entrylist.empty') : t('gui.entrylist.noMatch')}</div>
        <div style="font-size:12px">{entries.length === 0 ? t('gui.entrylist.emptyHint') : t('gui.entrylist.noMatchHint')}</div>
      </div>
    {:else}
      {#each grouped as g, i (g.entry.id)}
      {@const entry = g.entry}
      {@const entryTag = entry.tag || null}
      {@const prevEntry = grouped[i - 1]?.entry}
      {@const supersededGroup = supersededGroupAt[i]}
      {@const dimmed = isEntryDimmed(entry)}
      {@const entryPreviews = previewsOf(entry)}
      {#if g.showGroup}
        <div class="tag-group">
          <span class="tag-group-dot" style="--tag-c:{g.groupColor}"></span>
          <span class="tag-group-label" style="--tag-c:{g.groupColor}">{g.groupLabel}</span>
          <span class="tag-group-line"></span>
        </div>
      {/if}
      {#if entry.superseded && !prevEntry?.superseded && supersededGroup}
        <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
        <div class="superseded-header" onclick={() => toggleSuperseded(supersededGroup.key)}>
          <span class="arr">{isSupersededExpanded(supersededGroup.key) ? '▾' : '▸'}</span>
          <span>{t('gui.entrylist.superseded', { n: supersededGroup.count })}</span>
        </div>
      {/if}
      {#if !entry.superseded || (supersededGroup && isSupersededExpanded(supersededGroup.key))}
      <div class="tl-row">
        <div class="tl-rail" aria-hidden="true">
          <span class="tl-line"></span>
          <span
            class="tl-node"
            class:tagged={!!entryTag}
            class:ms={!!entry.milestone}
            class:superseded={entry.superseded}
            class:dim={dimmed}
            class:sel={entry.id === selectedId}
            style={entryTag && !entry.milestone ? `--tag-c:${tagColor(entryTag)}` : ''}
          ></span>
        </div>
      <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
      <div
        class="entry-card"
        class:active={entry.id === selectedId}
        class:tagged={!!entryTag}
        class:milestone={!!entry.milestone}
        class:dimmed={dimmed}
        class:superseded={entry.superseded}
        style={`${entryTag ? `--tag-color:${tagColor(entryTag)}` : ''}--card-delay:${Math.min(i, 15) * 24}ms`}
        onclick={(e) => { e.stopPropagation(); onSelect(entry.id); }}
        oncontextmenu={(e) => openCtx(e, entry)}
      >
        <button
          class="ms-badge"
          class:active={!!entry.milestone}
          title={entry.milestone ? t('gui.entrylist.milestoneOff') : t('gui.entrylist.milestoneOn')}
          onclick={(e) => { e.stopPropagation(); toggleMilestone(entry); }}
        >
          <svg viewBox="0 0 16 16" width="10" height="10" fill="currentColor"><path d="M8 .6l1.9 4.6 4.9.4-3.7 3.2 1.1 4.8L8 11.2 3.8 13.6l1.1-4.8L1.2 5.6l4.9-.4L8 .6z"/></svg>
        </button>
        <div class="top">
          <span class="hash">{entry.id.slice(0, 7)}</span>
          <span class="top-right">
            {#if entry.preview}
              <span
                class="preview-badge"
                class:active={entry.preview_enabled !== false}
                title={entry.preview_enabled === false ? t('gui.entrylist.previewOffTitle') : t('gui.entrylist.previewOnTitle')}
              >{previewLabel(entry)}</span>
            {/if}
            {#if entry.preview_errors && entry.preview_errors.length > 0}
              <span class="preview-error-badge" title={entry.preview_errors.join('\n')}>
                <svg viewBox="0 0 16 16" width="10" height="10" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d="M8 2.3 14.4 13.3H1.6L8 2.3z"/><path d="M8 6.6v2.8"/><circle cx="8" cy="11.6" r="0.7" fill="currentColor" stroke="none"/></svg>
                {t('gui.entrylist.previewFailed')}
              </span>
            {/if}
            <span class="date">{entry.timestamp.slice(0, 19).replace('T', ' ')}</span>
          </span>
        </div>
        <div class="msg">
          {entry.message}
          {#if entry.tag_category}
            <span class="tag-category-badge">{categoryLabel(entry.tag_category)}</span>
          {/if}
          {#if entry.tags && entry.tags.length > 0}
            {#each entry.tags as t}
              <span class="tag-badge" style="--tag-c:{tagColor(t)}">{t}</span>
            {/each}
          {:else if entryTag}
            <span class="tag-badge" style="--tag-c:{tagColor(entryTag)}">{entryTag}</span>
          {/if}
        </div>

        <!-- Section 0: Details -->
        <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
        <div class="section-header" onclick={(e) => { e.stopPropagation(); toggleSection(entry.id, 'details'); }}>
          <span class="arr">{hasSection(entry.id, 'details') ? '▾' : '▸'}</span>
          <span>{t('gui.entrylist.details')}</span>
        </div>
        {#if hasSection(entry.id, 'details')}
          <div class="section-body details-body">
            <div class="detail-row"><span class="detail-label">ID</span><span class="detail-value">{entry.id}</span></div>
            <div class="detail-row"><span class="detail-label">{t('gui.entrylist.time')}</span><span class="detail-value">{entry.timestamp}</span></div>
            <div class="detail-row"><span class="detail-label">{t('gui.entrylist.workflow')}</span><span class="detail-value">{categoryLabel(entry.tag_category) || t('gui.entrylist.uncategorized')}</span></div>
            <div class="detail-row"><span class="detail-label">{t('gui.entrylist.tags')}</span><span class="detail-value">{(entry.tags && entry.tags.length > 0 ? entry.tags.join(', ') : entryTag) || t('gui.entrylist.none')}</span></div>
            <div class="detail-row"><span class="detail-label">{t('gui.entrylist.files')}</span><span class="detail-value">{t('gui.entrylist.countSuffix', { n: entry.files.length })}</span></div>
            <div class="detail-row"><span class="detail-label">{t('gui.entrylist.preview')}</span><span class="detail-value">{t('gui.entrylist.countSuffix', { n: entryPreviews.length })}</span></div>
            {#if entry.preview_errors && entry.preview_errors.length > 0}
              <div class="detail-row"><span class="detail-label">{t('gui.entrylist.previewErrors')}</span><span class="detail-value">{t('gui.entrylist.countSuffix', { n: entry.preview_errors.length })}</span></div>
            {/if}
          </div>
        {/if}

        <!-- Section 1: File Changes -->
        <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
        <div class="section-header" onclick={(e) => { e.stopPropagation(); toggleSection(entry.id, 'files'); }}>
          <span class="arr">{hasSection(entry.id, 'files') ? '▾' : '▸'}</span>
          <span>{t('gui.entrylist.fileChanges')}</span>
        </div>
        {#if hasSection(entry.id, 'files')}
          <div class="section-body">
            {#each entry.files as f, i}
              {@const st = entry.file_status?.[i] || ''}
              <div class="file-status-line {statusClass(st)}">
                <span class="status-badge {statusClass(st)}">{statusIcon(st)}</span>
                <span class="status-path">{f}</span>
              </div>
            {/each}
          </div>
        {/if}

        {#if entryPreviews.length > 0}
          <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
          <div class="section-header" onclick={(e) => { e.stopPropagation(); toggleSection(entry.id, 'previews'); }}>
            <span class="arr">{hasSection(entry.id, 'previews') ? '▾' : '▸'}</span>
            <span>{t('gui.entrylist.previewsWithCount', { n: entryPreviews.length })}</span>
          </div>
          {#if hasSection(entry.id, 'previews')}
            <div class="section-body preview-list">
              {#each entryPreviews as p}
                <div class="preview-row">
                  <span class="preview-type-badge">{previewLabelForKind(p.type)}</span>
                  <span class="preview-file" title={p.file}>{p.file}</span>
                  <button
                    class="preview-toggle"
                    class:active={p.enabled !== false}
                    onclick={(e) => { e.stopPropagation(); togglePreviewFile(entry, p) }}
                    disabled={previewBusy === entry.id + ':' + p.path}
                  >
                    {p.enabled === false ? t('gui.entrylist.off') : t('gui.entrylist.on')}
                  </button>
                </div>
              {/each}
            </div>
          {/if}
        {/if}

        {#if entry.preview_errors && entry.preview_errors.length > 0}
          <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
          <div class="section-header" onclick={(e) => { e.stopPropagation(); toggleSection(entry.id, 'previewErrors'); }}>
            <span class="arr">{hasSection(entry.id, 'previewErrors') ? '▾' : '▸'}</span>
            <span>{t('gui.entrylist.previewErrorsWithCount', { n: entry.preview_errors.length })}</span>
          </div>
          {#if hasSection(entry.id, 'previewErrors')}
            <div class="section-body preview-error-list">
              {#each entry.preview_errors as err}
                <div class="preview-error-line" title={err}>{err}</div>
              {/each}
            </div>
          {/if}
        {/if}
      </div>
      </div>
      {/if}
    {/each}
    {/if}
  </div>
  {#if ctxMenu}
    {@const menu = ctxMenu}
    <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
    <div class="ctx-overlay" onclick={closeCtx} oncontextmenu={(e) => { e.preventDefault(); closeCtx(); }}></div>
    <div class="ctx-menu" style="left:{menu.x}px;top:{menu.y}px">
      <button class="ctx-item" onclick={ctxExport}>{t('common.export')}</button>
      <button
        class="ctx-item"
        onclick={ctxCompare}
        disabled={entries.findIndex((e) => e.id === menu.entry.id) < 0 || entries.findIndex((e) => e.id === menu.entry.id) + 1 >= entries.length}
      >{t('gui.entrylist.comparePrev')}</button>
      {#if menu.entry.preview}
        <button class="ctx-item" onclick={ctxTogglePreview} disabled={previewBusy === menu.entry.id}>
          {menu.entry.preview_enabled === false ? t('gui.entrylist.enableAllPreviews') : t('gui.entrylist.disableAllPreviews')}
        </button>
      {/if}
      <button class="ctx-item" onclick={ctxRollback} disabled={ctxRollbackDisabled} title={rollbackPoint ? t('gui.entrylist.rollbackPointTitle') : ''}>{t('gui.entrylist.rollback')}</button>
    </div>
  {/if}

  {#if compareResult}
    <div class="compare-overlay" role="button" tabindex="-1" onclick={() => (compareResult = null)} onkeydown={(e) => { if (e.key === 'Escape' || e.key === 'Enter') compareResult = null }}>
      <div class="compare-panel" role="presentation" onclick={(e) => e.stopPropagation()}>
        <div class="compare-head">
          <span class="compare-title">{compareResult.title}</span>
          <button onclick={() => (compareResult = null)}>×</button>
        </div>
        <div class="compare-body">
          {#if compareResult.diffs.length === 0}
            <div class="compare-empty">{t('gui.entrylist.noDiff')}</div>
          {:else}
            {#each compareResult.diffs as d}
              <div class="compare-file">
                <div class="compare-file-name">{d.file}</div>
                <pre>{d.diff}</pre>
              </div>
            {/each}
          {/if}
        </div>
      </div>
    </div>
  {/if}
  <div class="entries-footer">
    <div class="at-section">
      <label for="el-site-name">{t('gui.entrylist.siteName')}</label>
      {#if siteLocked}
        <div class="at-row">
          <div class="at-masked site-name-display" title={siteName}>{siteName}</div>
          <button class="at-save-btn site-open-btn" onclick={onOpenSite} title={t('gui.entrylist.openSiteTitle')}>
            <svg viewBox="0 0 16 16" width="12" height="12" fill="currentColor"><path d="M6.354 5.5H4a3 3 0 0 0 0 6h3a3 3 0 0 0 2.83-4H9c-.086 0-.17.01-.25.031a2 2 0 0 1-2.29 2.969A2 2 0 0 1 4 8.5v-.5h2.354a1 1 0 0 0 0-2zM12 4.5H9a3 3 0 0 0-2.83 4h1.049a2 2 0 0 1 2.29-2.969A2 2 0 0 1 12 7.5v.5H9.646a1 1 0 0 0 0 2H12a3 3 0 0 0 0-6z"/></svg>
            {t('gui.entrylist.openSite')}
          </button>
        </div>
      {:else}
        <div class="at-row">
          <input
            type="text"
            id="el-site-name"
            class="at-input"
            bind:value={siteInput}
            placeholder={t('gui.entrylist.siteNamePlaceholder')}
            onkeydown={(e) => { if (e.key === 'Enter') saveSiteName() }}
          />
          <button
            class="at-save-btn"
            class:saved={!siteDirty}
            onclick={saveSiteName}
            disabled={siteSaving || !siteDirty}
          >
            {siteSaving ? t('gui.entrylist.saving') : siteDirty ? t('gui.entrylist.save') : t('gui.entrylist.saved')}
          </button>
        </div>
        <div class="site-hint">{t('gui.entrylist.siteHint')}</div>
      {/if}
    </div>
    <div class="at-section">
      <label for="el-access-token">{t('gui.entrylist.accessToken')}</label>
      <div class="at-row">
        {#if editingToken}
          <input
            type="text"
            id="el-access-token"
            class="at-input"
            bind:value={tokenInput}
            placeholder={t('gui.entrylist.accessTokenPlaceholder')}
          />
          {#if !tokenInput}
            <button class="at-gen-btn" onclick={handleGenToken}>{t('gui.entrylist.generate')}</button>
          {/if}
          <button
            class="at-save-btn"
            class:saved={!isDirty}
            onclick={saveToken}
            disabled={tokenSaving || !isDirty}
          >
            {tokenSaving ? t('gui.entrylist.saving') : isDirty ? t('gui.entrylist.save') : t('gui.entrylist.saved')}
          </button>
        {:else if accessToken}
          <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
          <div
            class="at-masked"
            class:copied={copyFeedback}
            onclick={copyToken}
            ondblclick={() => { editingToken = true; tokenInput = accessToken }}
            title={t('gui.entrylist.copyEditTitle')}
          >
            {#if copyFeedback}
              {t('gui.entrylist.copied')}
            {:else}
              {'*'.repeat(Math.min(accessToken.length, 16))}
            {/if}
          </div>
        {:else}
          <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
          <div class="at-empty" onclick={() => { editingToken = true; tokenInput = '' }} title={t('gui.entrylist.setTokenTitle')}>
            {t('gui.entrylist.notSet')}
          </div>
        {/if}
      </div>
    </div>
  </div>
</div>

<style>
  .entries-toolbar {
    display: flex;
    align-items: center;
    flex-wrap: nowrap;
    gap: 5px;
    width: 100%;
    box-sizing: border-box;
    padding: 6px 8px;
    border-bottom: 1px solid var(--border);
    background: var(--surface);
    flex-shrink: 0;
    min-height: 34px;
  }
  .tl-title {
    font-size: 10px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 1px;
    color: var(--text-dim);
    flex-shrink: 0;
  }
  .tl-local-btn {
    flex-shrink: 0;
    width: 24px;
    height: 24px;
    padding: 0;
    border-radius: var(--radius-sm);
    background: transparent;
    border: 1px solid var(--border-strong);
    color: var(--text-dim);
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    transition: background 0.12s, color 0.12s, border-color 0.12s;
  }
  .tl-local-btn:hover {
    background: var(--accent-soft);
    border-color: var(--accent);
    color: var(--accent);
  }
  .entries-toolbar input,
  .entries-toolbar select {
    padding: 3px 8px;
    font-size: 11.5px;
    border-radius: var(--radius-sm);
  }
  .entries-toolbar input {
    flex: 1 1 auto;
    min-width: 0;
    width: auto;
  }
  .entries-toolbar select {
    flex: 0 1 auto;
    min-width: 0;
    max-width: 40%;
    width: auto;
  }
  .compare-overlay {
    position: fixed;
    inset: 0;
    z-index: 999;
    background: var(--dialog-overlay);
    backdrop-filter: blur(3px);
    -webkit-backdrop-filter: blur(3px);
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
    animation: fade-in 0.12s var(--ease);
  }
  .compare-panel {
    width: min(900px, 92vw);
    max-height: 86vh;
    display: flex;
    flex-direction: column;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius-lg);
    overflow: hidden;
    box-shadow: var(--shadow-lg);
  }
  .compare-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 8px 14px;
    border-bottom: 1px solid var(--border);
    font-weight: 600;
    font-size: 13px;
  }
  .compare-head button {
    background: transparent;
    border: none;
    color: var(--text-dim);
    font-size: 18px;
    cursor: pointer;
    padding: 0 4px;
    line-height: 1;
  }
  .compare-head button:hover { color: var(--text); }
  .compare-body {
    flex: 1;
    overflow: auto;
    padding: 10px 14px;
  }
  .compare-file { margin-bottom: 14px; }
  .compare-file-name { font-weight: 600; margin-bottom: 4px; font-size: 12.5px; }
  .compare-file pre {
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    padding: 8px;
    font-size: 11px;
    overflow: auto;
    white-space: pre-wrap;
    word-break: break-all;
  }
  .compare-empty { color: var(--text-dim); padding: 20px; text-align: center; }
  .top-right {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  /* 竖轨时间线：脊线 + 节点 + 无边框条目行 */
  .entries-scroll { padding: 4px 10px 12px; }
  .tl-row {
    display: flex;
    align-items: stretch;
    gap: 8px;
  }
  .tl-rail {
    width: 15px;
    flex-shrink: 0;
    position: relative;
    display: flex;
    justify-content: center;
  }
  .tl-line {
    position: absolute;
    top: -6px;
    bottom: -6px;
    left: 50%;
    width: 2px;
    margin-left: -1px;
    background: var(--border);
    border-radius: 1px;
  }
  .tl-node {
    position: relative;
    z-index: 1;
    width: 9px;
    height: 9px;
    margin-top: 16px;
    border-radius: 50%;
    background: var(--surface3);
    box-shadow: 0 0 0 3px var(--surface);
    transition: background 0.16s var(--ease), box-shadow 0.2s var(--ease), transform 0.16s var(--ease-out);
  }
  /* 标签节点色随主题与正文色混合：日间更实、夜间更亮 */
  .tl-node.tagged { background: color-mix(in srgb, var(--tag-c) 76%, var(--text)); }
  .tl-node.sel { background: var(--tint); }
  .tl-node.ms { background: var(--accent); }
  .tl-node.superseded { background: var(--border-strong); }
  .tl-node.dim { opacity: 0.45; }
  .entries .entry-card {
    flex: 1;
    min-width: 0;
    position: relative;
    border: 1px solid transparent;
    border-radius: var(--radius);
    background: transparent;
    box-shadow: none;
    padding: 7px 10px;
    margin-bottom: 2px;
    transition: background-color var(--dur) var(--ease), border-color var(--dur) var(--ease),
      color var(--dur) var(--ease);
    /* 列表出现动画：轻 fadeUp + 逐条 stagger（--card-delay） */
    animation: card-in 0.26s var(--ease-out) backwards;
    animation-delay: var(--card-delay, 0ms);
  }
  @keyframes card-in {
    from { opacity: 0; transform: translateY(4px); }
    to { opacity: 1; transform: translateY(0); }
  }
  @media (prefers-reduced-motion: reduce) {
    .entries .entry-card { animation: none; }
  }
  .entry-card .top {
    display: flex; justify-content: space-between; align-items: baseline;
    margin-bottom: 2px;
  }
  .entry-card .hash { font-size: 10.5px; color: var(--text-dim); font-family: var(--mono); }
  .entry-card .date { font-size: 10.5px; color: var(--text-dim); }
  .entry-card .msg { font-size: 12.5px; font-weight: 550; margin-bottom: 2px; }
  .entries .entry-card:hover {
    background: var(--surface2);
    border-color: transparent;
    box-shadow: none;
  }
  .entries .entry-card.active {
    background: var(--accent-soft);
    border-color: color-mix(in srgb, var(--accent) 35%, transparent);
    box-shadow: none;
  }
  .ms-badge {
    position: absolute;
    top: -5px;
    left: -5px;
    width: 19px;
    height: 19px;
    border-radius: 50%;
    display: flex;
    align-items: center;
    justify-content: center;
    background: var(--surface);
    border: 1px solid var(--border);
    color: var(--text-dim);
    cursor: pointer;
    padding: 0;
    opacity: 0;
    visibility: hidden;
    transform: scale(0.85);
    transition: opacity 0.12s ease, transform 0.12s ease, visibility 0.12s, background 0.12s, color 0.12s, border-color 0.12s;
    box-shadow: var(--shadow-sm);
    z-index: 2;
  }
  .entry-card:hover .ms-badge,
  .entry-card.milestone .ms-badge {
    opacity: 1;
    visibility: visible;
    transform: scale(1);
  }
  .ms-badge:hover {
    color: var(--accent);
    border-color: var(--accent);
  }
  .ms-badge.active {
    background: var(--accent-fill);
    border-color: var(--accent-fill);
    color: #fff;
  }
  .ms-badge.active:hover {
    background: var(--accent-fill-hover);
    border-color: var(--accent-fill-hover);
    color: #fff;
  }
  .preview-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-size: 8.5px;
    font-weight: 700;
    padding: 0 5px;
    border-radius: 3px;
    background: var(--surface2);
    border: 1px solid transparent;
    color: var(--text-dim);
    margin-right: 6px;
    vertical-align: 1px;
    user-select: none;
    line-height: 1.9;
    letter-spacing: 0.3px;
    text-transform: uppercase;
  }
  .preview-badge.active {
    color: var(--accent);
    background: var(--accent-soft);
  }
  .preview-badge:not(.active) {
    opacity: 0.55;
    text-decoration: line-through;
  }
  .preview-error-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-size: 8.5px;
    font-weight: 700;
    padding: 0 5px;
    border-radius: 3px;
    background: color-mix(in srgb, var(--error) 10%, transparent);
    border: 1px solid color-mix(in srgb, var(--error) 40%, transparent);
    color: var(--error);
    margin-right: 6px;
    vertical-align: 1px;
    user-select: none;
    cursor: help;
    line-height: 1.9;
  }
  .superseded-header {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 4px 9px;
    margin: 3px 0 3px 23px;
    font-size: 11px;
    font-weight: 600;
    color: var(--text-dim);
    background: transparent;
    border: 1px dashed var(--border-strong);
    border-radius: 999px;
    cursor: pointer;
    user-select: none;
    transition: color 0.12s, border-color 0.12s;
  }
  .superseded-header:hover {
    border-color: var(--accent);
    color: var(--accent);
  }
  .superseded-header .arr {
    font-size: 9px;
  }
  .entries .entry-card.milestone {
    background: color-mix(in srgb, var(--accent) 5%, transparent);
    border-color: color-mix(in srgb, var(--accent) 24%, transparent);
  }
  .entries .entry-card.milestone:hover {
    border-color: color-mix(in srgb, var(--accent) 40%, transparent);
  }
  .entries .entry-card.milestone.active {
    border-color: color-mix(in srgb, var(--accent) 45%, transparent);
  }
  .entry-card.milestone .msg {
    font-weight: 650;
  }
  /* 被顶替记录（superseded）：整行灰显（与 dimmed 叠加自然） */
  .entries .entry-card.superseded {
    background: transparent;
    border-color: transparent;
    color: var(--text-dim);
    box-shadow: none;
  }
  .entries .entry-card.superseded:hover {
    background: var(--surface2);
    border-color: transparent;
  }
  .entry-card.superseded .hash,
  .entry-card.superseded .date {
    color: var(--text-dim);
  }
  .section-header {
    display: flex;
    align-items: center;
    gap: 5px;
    margin-top: 5px;
    padding: 3px 0;
    font-size: 10.5px;
    font-weight: 600;
    letter-spacing: 0.2px;
    color: var(--text-dim);
    cursor: pointer;
    user-select: none;
    border-top: 1px solid var(--border);
    transition: color 0.12s;
  }
  .section-header:hover { color: var(--accent); }
  .section-header .arr { font-size: 8.5px; width: 10px; flex-shrink: 0; }
  .section-body { padding: 3px 0 2px 15px; font-size: 11.5px; }
  .details-body { display: flex; flex-direction: column; gap: 1px; }
  .detail-row { display: flex; gap: 8px; font-size: 11.5px; }
  .detail-label { flex: 0 0 36px; color: var(--text-dim); }
  .detail-value { flex: 1; min-width: 0; overflow-wrap: anywhere; color: var(--text); }
  .file-status-line { display: flex; align-items: center; gap: 6px; padding: 1px 0; font-family: var(--mono); font-size: 11px; }
  .preview-list { display: flex; flex-direction: column; gap: 3px; }
  .preview-row { display: flex; align-items: center; gap: 6px; padding: 1px 0; }
  .preview-type-badge {
    display: inline-flex; align-items: center; justify-content: center;
    width: 26px; height: 16px; flex-shrink: 0;
    font-size: 9px; font-weight: 700;
    border-radius: 3px; background: var(--surface2);
    color: var(--text-dim);
    text-transform: uppercase;
    letter-spacing: 0.3px;
  }
  .preview-file {
    flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
    color: var(--text); font-family: var(--mono); font-size: 11px;
  }
  .preview-toggle {
    flex-shrink: 0;
    padding: 0 8px; font-size: 10.5px; font-weight: 600;
    border-radius: 3px; border: 1px solid var(--border-strong); background: var(--surface2);
    color: var(--text-dim); cursor: pointer;
    line-height: 1.7;
  }
  .preview-toggle.active { color: var(--success); border-color: color-mix(in srgb, var(--success) 45%, transparent); background: var(--success-soft); }
  .preview-toggle:disabled { opacity: 0.4; cursor: default; }
  .preview-error-list { display: flex; flex-direction: column; gap: 3px; }
  .preview-error-line {
    padding: 2px 6px;
    border-radius: 4px;
    background: color-mix(in srgb, var(--error) 7%, transparent);
    border: 1px solid color-mix(in srgb, var(--error) 25%, transparent);
    color: var(--error);
    font-size: 10.5px;
    font-family: var(--mono);
    overflow-wrap: anywhere;
  }
  .status-badge {
    width: 16px; height: 16px;
    display: inline-flex; align-items: center; justify-content: center;
    border-radius: 999px;
    font-weight: 700; font-size: 11px;
    flex-shrink: 0;
  }
  .status-path { color: var(--text); }
  .st-add { color: var(--success); background: var(--success-soft); }
  .st-del { color: var(--error); background: color-mix(in srgb, var(--error) 10%, transparent); }
  .st-mod { color: var(--warning); background: var(--warning-soft); }

  .model-entry { margin-bottom: 6px; }

  .model-err { font-size: 11px; color: var(--text-dim); padding: 8px; text-align: center; background: var(--surface2); border-radius: var(--radius-sm); }
  .open-web-btn {
    margin-top: 6px;
    padding: 3px 12px;
    border-radius: var(--radius-sm);
    border: 1px solid var(--accent);
    background: transparent;
    color: var(--accent);
    font-size: 11px;
    font-weight: 500;
    cursor: pointer;
    transition: background 0.12s var(--ease), color 0.12s var(--ease);
  }
  .open-web-btn:hover {
    background: var(--accent-soft);
    color: var(--accent);
  }
  .tag-group { display: flex; align-items: center; gap: 7px; margin: 10px 0 5px; margin-left: 23px; }
  .tag-group-dot { width: 7px; height: 7px; border-radius: 50%; flex-shrink: 0; box-shadow: 0 0 0 2.5px var(--surface); background: color-mix(in srgb, var(--tag-c) 78%, var(--text)); }
  .tag-group-label { font-size: 11px; font-weight: 700; letter-spacing: 0.2px; color: color-mix(in srgb, var(--tag-c) 72%, var(--text)); }
  .tag-group-line { flex: 1; height: 1px; background: var(--border); }
  .tag-badge {
    display: inline-block;
    font-size: 9.5px;
    font-weight: 600;
    padding: 0 7px;
    border-radius: 999px;
    margin-left: 5px;
    vertical-align: middle;
    line-height: 1.8;
    color: color-mix(in srgb, var(--tag-c) 50%, var(--text));
    background: color-mix(in srgb, var(--tag-c) 13%, transparent);
  }
  .tag-category-badge {
    display: inline-block;
    font-size: 9.5px;
    font-weight: 600;
    padding: 0 7px;
    border-radius: 999px;
    margin-left: 5px;
    vertical-align: middle;
    line-height: 1.8;
    color: var(--text-dim);
    background: var(--surface2);
  }
  .entries-footer {
    flex-shrink: 0;
    padding: 8px 10px 6px;
    border-top: 1px solid var(--border);
    background: var(--surface);
  }
  .at-section label {
    display: block;
    font-size: 10.5px;
    color: var(--text-dim);
    margin-bottom: 3px;
  }
  .at-section + .at-section { margin-top: 8px; }
  .at-row {
    display: flex;
    gap: 4px;
    align-items: center;
  }
  .at-input {
    flex: 1;
    font-size: 11px;
    padding: 2px 7px;
    border-radius: var(--radius-sm);
    font-family: var(--mono);
  }
  .at-masked {
    flex: 1;
    font-size: 11px;
    padding: 2px 7px;
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--surface);
    color: var(--text-dim);
    cursor: pointer;
    user-select: none;
    transition: background 0.12s, border-color 0.12s;
    font-family: var(--mono);
    line-height: 1.8;
  }
  .at-masked:hover {
    background: var(--surface2);
    border-color: var(--accent);
  }
  .at-masked.copied {
    color: var(--success);
    border-color: color-mix(in srgb, var(--success) 50%, transparent);
  }
  .at-empty {
    flex: 1;
    font-size: 11px;
    padding: 2px 7px;
    border: 1px dashed var(--border-strong);
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-dim);
    cursor: pointer;
    user-select: none;
    text-align: center;
    transition: background 0.12s, border-color 0.12s, color 0.12s;
    line-height: 1.8;
  }
  .at-empty:hover {
    background: var(--accent-soft);
    border-color: var(--accent);
    color: var(--accent);
  }
  .at-gen-btn {
    font-size: 10px;
    padding: 2px 9px;
    border-radius: var(--radius-sm);
    background: transparent;
    border: 1px dashed var(--accent);
    color: var(--accent);
    cursor: pointer;
    white-space: nowrap;
    transition: background 0.12s;
  }
  .at-gen-btn:hover {
    background: var(--accent-soft);
  }
  .at-save-btn {
    font-size: 10px;
    padding: 2px 9px;
    border-radius: var(--radius-sm);
    background: var(--surface);
    border: 1px solid var(--border-strong);
    color: var(--text);
    cursor: pointer;
    white-space: nowrap;
    transition: background 0.12s;
  }
  .at-save-btn:hover:not(:disabled) {
    background: var(--surface2);
  }
  .at-save-btn:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .at-save-btn.saved {
    opacity: 0.5;
    cursor: default;
    pointer-events: none;
  }
  .site-name-display {
    flex: 1;
    font-family: var(--mono);
    cursor: default;
  }
  .site-name-display:hover {
    background: var(--surface);
    border-color: var(--border-strong);
  }
  .site-open-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    background: var(--accent-fill) !important;
    border-color: var(--accent-fill) !important;
    color: #fff !important;
    font-weight: 600;
  }
  .site-open-btn:hover:not(:disabled) {
    background: var(--accent-fill-hover) !important;
    border-color: var(--accent-fill-hover) !important;
  }
  .site-hint {
    font-size: 10px;
    color: var(--text-dim);
    margin-top: 4px;
  }
  .entry-card.dimmed {
    opacity: 0.4;
  }
  .ctx-overlay {
    position: fixed;
    inset: 0;
    z-index: 40;
  }
  .ctx-menu {
    position: fixed;
    z-index: 41;
    min-width: 124px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--radius);
    padding: 4px;
    box-shadow: var(--shadow-lg);
    animation: ctx-in 0.1s var(--ease);
  }
  @keyframes ctx-in {
    from { opacity: 0; transform: scale(0.98) translateY(-2px); }
    to { opacity: 1; transform: scale(1) translateY(0); }
  }
  .ctx-item {
    display: block;
    width: 100%;
    text-align: left;
    padding: 5px 9px;
    font-size: 12px;
    border-radius: 4px;
    background: transparent;
    border: none;
    color: var(--text);
    cursor: pointer;
  }
  .ctx-item:hover:not(:disabled) {
    background: var(--surface2);
    color: var(--accent);
  }
  .ctx-item:disabled {
    opacity: 0.4;
    cursor: default;
  }
</style>
