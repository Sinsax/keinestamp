export interface FileTreeNode {
  name: string
  path: string
  isDir: boolean
  children: FileTreeNode[]
}

function sortTree(nodes: FileTreeNode[]) {
  nodes.sort((a, b) => {
    const dirA = a.isDir || a.children.length > 0
    const dirB = b.isDir || b.children.length > 0
    if (dirA && !dirB) return -1
    if (!dirA && dirB) return 1
    return a.name.localeCompare(b.name)
  })
  for (const n of nodes) {
    if (n.children.length > 0) sortTree(n.children)
  }
}

export function buildFileTree(paths: string[], dirs?: Iterable<string>): FileTreeNode[] {
  const dirSet = new Set(dirs ?? [])
  const root: FileTreeNode[] = []
  // 用 Map 按完整路径定位节点：旧实现每层都对 children 线性 find，大文件树是 O(n²)
  const nodesByPath = new Map<string, FileTreeNode>()

  for (const fullPath of paths) {
    const normalized = fullPath.replace(/\\/g, '/')
    const parts = normalized.split('/').filter(Boolean)
    let current = root
    let parentPath = ''

    for (const part of parts) {
      const nodePath = parentPath ? `${parentPath}/${part}` : part
      let node = nodesByPath.get(nodePath)

      if (!node) {
        node = {
          name: part,
          path: nodePath,
          isDir: dirSet.has(nodePath),
          children: [],
        }
        nodesByPath.set(nodePath, node)
        current.push(node)
      }

      current = node.children
      parentPath = nodePath
    }
  }

  sortTree(root)
  return root
}
