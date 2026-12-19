<script lang="ts">
  import { onDestroy, tick } from 'svelte'
  import type { TagGroup } from '../api'
  import { t } from './i18n/index.svelte'

  let {
    groups = $bindable([] as TagGroup[]),
    dirty = $bindable(false),
    onReset = () => {},
    resetLabel = '',
    resetTitle = '',
  }: {
    groups?: TagGroup[]
    dirty?: boolean
    onReset?: () => void
    resetLabel?: string
    resetTitle?: string
  } = $props()

  let tagDrafts = $state<Record<string, string>>({})
  let editingTagFor = $state<string | null>(null)
  let tagInputEl = $state<HTMLInputElement | null>(null)
  let confirmFlowId = $state<string | null>(null)
  let confirmFlowTimer: ReturnType<typeof setTimeout> | undefined

  // 流程被外部替换（加载/恢复）后，清掉指向已不存在流程的临时状态
  $effect(() => {
    const ids = new Set(groups.map((g) => g.id))
    if (confirmFlowId && !ids.has(confirmFlowId)) confirmFlowId = null
    if (editingTagFor && !ids.has(editingTagFor)) editingTagFor = null
  })

  onDestroy(() => {
    if (confirmFlowTimer) clearTimeout(confirmFlowTimer)
  })

  // 流程 id 写入历史记录的 tag_category；删除流程后不复用旧 id，避免旧记录被错误归属
  function nextFlowId(): string {
    const used = new Set(groups.map((g) => g.id))
    let id = ''
    do {
      id = `flow-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 6)}`
    } while (used.has(id))
    return id
  }

  function nextFlowLabel(): string {
    const baseLabel = t('gui.settings.tags.newFlowLabel')
    const used = new Set(groups.map((g) => g.label.trim()))
    if (!used.has(baseLabel)) return baseLabel
    let n = 2
    while (used.has(`${baseLabel} ${n}`)) n++
    return `${baseLabel} ${n}`
  }

  /** 展开某个流程的标签输入框并聚焦 */
  async function startAddTag(groupId: string) {
    editingTagFor = groupId
    await tick()
    tagInputEl?.focus()
  }

  function cancelAddTag() {
    editingTagFor = null
  }

  /** 删除流程需要二次确认：第一次点击进入确认态，4 秒无操作自动还原 */
  function armRemoveFlow(id: string) {
    if (groups.length <= 1) return
    if (confirmFlowId === id) {
      confirmFlowId = null
      if (confirmFlowTimer) clearTimeout(confirmFlowTimer)
      removeFlow(id)
      return
    }
    confirmFlowId = id
    if (confirmFlowTimer) clearTimeout(confirmFlowTimer)
    confirmFlowTimer = setTimeout(() => {
      confirmFlowId = null
    }, 4000)
  }

  function addFlow() {
    const id = nextFlowId()
    groups = [...groups, { id, label: nextFlowLabel(), tags: [] }]
    tagDrafts[id] = ''
    dirty = true
  }

  function removeFlow(id: string) {
    if (groups.length <= 1) return
    groups = groups.filter((g) => g.id !== id)
    const next = { ...tagDrafts }
    delete next[id]
    tagDrafts = next
    dirty = true
  }

  function addTag(group: TagGroup) {
    const tag = (tagDrafts[group.id] || '').trim()
    if (!tag) return
    if (!group.tags.includes(tag)) group.tags = [...group.tags, tag]
    tagDrafts[group.id] = ''
    dirty = true
  }

  function removeTag(group: TagGroup, tag: string) {
    group.tags = group.tags.filter((t) => t !== tag)
    dirty = true
  }
</script>

{#each groups as group, i (group.id)}
  <div class="flow-card">
    <div class="flow-head">
      <span class="flow-index" aria-hidden="true">{i + 1}</span>
      <input
        class="flow-label"
        type="text"
        bind:value={group.label}
        oninput={() => (dirty = true)}
        placeholder={t('gui.settings.tags.flowNamePlaceholder')}
        aria-label={t('gui.settings.tags.flowNameAria')}
        title={t('gui.settings.tags.flowNameTip')}
      />
      <span class="flow-count">{t('gui.settings.tags.tagCount', { n: group.tags.length })}</span>
      <button
        class="mini-btn del"
        class:armed={confirmFlowId === group.id}
        onclick={() => armRemoveFlow(group.id)}
        disabled={groups.length <= 1}
        title={groups.length <= 1 ? t('gui.settings.err.keepOneFlow') : t('gui.settings.tags.deleteFlowTipReasons')}
      >
        {confirmFlowId === group.id ? t('gui.settings.tags.deleteFlowArmed') : t('gui.settings.tags.deleteFlow')}
      </button>
    </div>
    <div class="flow-tags">
      {#each group.tags as tag (tag)}
        <span class="flow-tag" title={t('gui.settings.tags.tagChipTip')}>
          {tag}
          <button class="tag-x" onclick={() => removeTag(group, tag)} title={t('gui.settings.tags.removeTag')} aria-label={t('gui.settings.tags.removeTag')}>×</button>
        </span>
      {/each}
      {#if group.tags.length === 0}
        <span class="flow-tag-empty">{t('gui.settings.tags.emptyTags')}</span>
      {/if}
    </div>
    {#if editingTagFor === group.id}
      <div class="flow-add">
        <input
          type="text"
          bind:this={tagInputEl}
          bind:value={tagDrafts[group.id]}
          placeholder={t('gui.settings.tags.tagPlaceholder')}
          aria-label={t('gui.settings.tags.newTagAria')}
          onkeydown={(e) => { if (e.key === 'Enter') { e.preventDefault(); addTag(group) } else if (e.key === 'Escape') { e.preventDefault(); cancelAddTag() } }}
          onblur={() => { if (!(tagDrafts[group.id] || '').trim()) editingTagFor = null }}
        />
        <button class="mini-btn" onclick={() => addTag(group)} disabled={!(tagDrafts[group.id] || '').trim()}>{t('common.add')}</button>
        <button class="mini-btn ghost" onclick={cancelAddTag}>{t('common.cancel')}</button>
      </div>
    {:else}
      <button class="flow-add-btn" onclick={() => startAddTag(group.id)} title={t('gui.settings.tags.addTagTip')}>
        + {t('gui.settings.tags.addTag')}
      </button>
    {/if}
  </div>
{/each}
<div class="flow-actions">
  <button class="mini-btn" onclick={addFlow} title={t('gui.settings.tags.addFlowTip')}>+ {t('gui.settings.tags.addFlow')}</button>
  {#if resetLabel}
    <button class="mini-btn ghost" onclick={onReset} title={resetTitle}>{resetLabel}</button>
  {/if}
</div>

<style>
  .flow-card {
    margin-top: 10px;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--surface2);
  }
  .flow-head { display: flex; align-items: center; gap: 8px; }
  .flow-label { flex: 1; min-width: 0; font-size: 12px; padding: 3px 8px; }
  .mini-btn {
    font-size: 11px;
    padding: 3px 10px;
    border-radius: var(--radius-sm);
    cursor: pointer;
    background: var(--surface);
    border: 1px solid var(--border-strong);
    color: var(--text);
    white-space: nowrap;
  }
  .mini-btn:hover:not(:disabled) { background: var(--surface3); }
  .mini-btn:disabled { opacity: 0.4; cursor: default; }
  .mini-btn.del { color: var(--error); border-color: color-mix(in srgb, var(--error) 35%, transparent); }
  .flow-tags { display: flex; flex-wrap: wrap; align-items: center; gap: 5px; margin-top: 7px; }
  .flow-tag {
    display: inline-flex;
    align-items: center;
    gap: 3px;
    font-size: 11px;
    padding: 1px 4px 1px 8px;
    border-radius: 999px;
    background: color-mix(in srgb, var(--accent) 12%, transparent);
    color: var(--text);
  }
  .tag-x {
    border: none;
    background: transparent;
    color: var(--text-dim);
    cursor: pointer;
    font-size: 12px;
    line-height: 1;
    padding: 0 3px;
    border-radius: 50%;
  }
  .tag-x:hover { color: var(--error); background: transparent; }
  .flow-tag-empty { font-size: 10.5px; color: var(--text-dim); }
  .flow-add { display: flex; gap: 6px; margin-top: 7px; }
  .flow-add input { flex: 1; min-width: 0; font-size: 11.5px; padding: 2px 8px; }
  .flow-actions { display: flex; align-items: center; gap: 6px; margin-top: 10px; }
  .flow-index {
    font-size: 10px; color: var(--text-dim); min-width: 12px; text-align: right;
    font-variant-numeric: tabular-nums; flex-shrink: 0;
  }
  .flow-count { font-size: 10px; color: var(--text-dim); white-space: nowrap; flex-shrink: 0; }
  .flow-add-btn {
    margin-top: 8px; font-size: 11px; padding: 2px 10px;
    border: 1px dashed var(--border-strong); border-radius: 999px;
    background: transparent; color: var(--text-dim); cursor: pointer;
    transition: color 0.12s var(--ease), border-color 0.12s var(--ease);
  }
  .flow-add-btn:hover { color: var(--accent); border-color: var(--accent); }
  .mini-btn.ghost { background: transparent; border-color: transparent; color: var(--text-dim); }
  .mini-btn.ghost:hover:not(:disabled) { background: var(--surface3); color: var(--text); }
  .mini-btn.del.armed {
    background: color-mix(in srgb, var(--error) 18%, transparent);
    border-color: var(--error); color: var(--error); font-weight: 600;
  }
</style>
