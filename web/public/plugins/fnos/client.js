(() => {
  if (window.__kimiFnosPlugin) return
  window.__kimiFnosPlugin = true

  const BASE = '/app/kimicode-fnos/'
  const STORAGE_KEY = 'kimicode-fnos.fnos-file-authorization'
  const selected = readAuthorization()
  let projectPaths = []
  let uploading = false
  let renderedWorkspacePaths = ''

  const style = document.createElement('style')
  style.textContent = `
    .fnos-workspace{display:grid;gap:4px;margin:8px 0;padding:10px 12px;border:1px solid var(--color-line,rgba(0,0,0,.12));border-radius:12px;background:var(--color-surface,#f5f5f5);font-family:inherit}
    .fnos-workspace span{font-size:12px;line-height:1.4;color:var(--color-text-muted,rgba(0,0,0,.6))}
    .fnos-workspace code{font-size:12px;line-height:1.45;font-family:ui-monospace,"SF Mono",SFMono-Regular,Menlo,Consolas,"PingFang SC","Microsoft YaHei UI","Noto Sans CJK SC",monospace;color:var(--color-text,rgba(0,0,0,.9));overflow-wrap:anywhere;white-space:normal}
    .fnos-nas-button{min-height:44px;padding:0 12px;border:1px solid var(--color-accent-bd,rgba(23,131,255,.25));border-radius:10px;background:var(--color-accent-soft,#e8f3ff);color:var(--color-accent,#1783ff);font:500 12px/1.2 inherit;letter-spacing:0.01em;white-space:nowrap;cursor:pointer;touch-action:manipulation}
    .fnos-nas-button:hover:not(:disabled){background:var(--color-accent,#1783ff);color:var(--color-text-on-accent,#fff)}
    .fnos-nas-button:disabled{opacity:.55;cursor:default}
    .fnos-notice{position:fixed;z-index:99999;right:20px;bottom:20px;max-width:min(420px,calc(100vw - 32px));padding:12px 16px;border:1px solid var(--color-line,rgba(0,0,0,.15));border-left:3px solid var(--color-accent,#1783ff);border-radius:12px;background:var(--color-surface-raised,#fff);color:var(--color-text,rgba(0,0,0,.9));box-shadow:0 12px 32px rgba(0,0,0,.18);font:14px/1.5 inherit;overflow-wrap:anywhere}
    @media(max-width:768px){.fnos-notice{right:16px;bottom:calc(88px + env(safe-area-inset-bottom,0px));left:16px;max-width:none}.fnos-nas-button{padding:0 10px}}
  `
  document.head.appendChild(style)

  function notify(message) {
    document.querySelector('.fnos-notice')?.remove()
    const item = document.createElement('div')
    item.className = 'fnos-notice'
    item.setAttribute('role', 'status')
    item.textContent = message
    ;(document.body || document.documentElement).appendChild(item)
    window.setTimeout(() => item.remove(), 5000)
  }

  function render() {
    const actions = document.querySelector('.sidebar-actions')
    let badge = document.querySelector('.fnos-workspace')
    if (!actions?.parentElement || projectPaths.length === 0) {
      badge?.remove()
      renderedWorkspacePaths = ''
    } else {
      if (!badge) {
        badge = document.createElement('div')
        badge.className = 'fnos-workspace'
        renderedWorkspacePaths = ''
      }
      const key = JSON.stringify(projectPaths)
      if (renderedWorkspacePaths !== key) {
        const label = document.createElement('span')
        label.textContent = '飞牛工作区'
        const paths = projectPaths.map(path => {
          const code = document.createElement('code')
          code.textContent = path
          return code
        })
        badge.replaceChildren(label, ...paths)
        renderedWorkspacePaths = key
      }
      if (actions.nextElementSibling !== badge) actions.insertAdjacentElement('afterend', badge)
    }

    const input = document.querySelector('input.file-input-hidden[type="file"]')
    const toolbar = document.querySelector('.toolbar-left')
    let button = document.querySelector('.fnos-nas-button')
    if (!input || !toolbar || projectPaths.length === 0) {
      button?.remove()
      return
    }
    if (!button) {
      button = document.createElement('button')
      button.type = 'button'
      button.className = 'fnos-nas-button'
      button.title = '从当前飞牛工作区选择文件（本地文件请使用原附件按钮）'
      button.addEventListener('click', chooseNasFile)
    }
    const label = uploading ? '正在添加…' : '从 NAS 选择'
    if (button.textContent !== label) button.textContent = label
    button.disabled = uploading
    if (button.parentElement !== toolbar) toolbar.appendChild(button)
  }

  async function loadState() {
    try {
      const response = await fetch(`${BASE}api/plugin/fnos/state`, { cache: 'no-store' })
      const data = await response.json()
      projectPaths = response.ok && data.authorized && Array.isArray(data.paths)
        ? data.paths.filter(path => typeof path === 'string' && path.startsWith('/'))
        : []
    } catch {
      projectPaths = []
    }
    render()
  }

  function chooseNasFile() {
    if (projectPaths.length === 0 || uploading) return
    const state = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')
    sessionStorage.setItem(STORAGE_KEY, JSON.stringify({ state, time: Date.now() }))
    const url = new URL('/app-auth/pick-user-file', location.origin)
    url.searchParams.set('appName', 'kimicode-fnos')
    url.searchParams.set('redirectUri', location.href)
    url.searchParams.set('state', state)
    url.searchParams.set('sidebarGroup', 'myFiles,otherShare,favorites')
    location.assign(url.href)
  }

  function readAuthorization() {
    const params = new URLSearchParams(location.search)
    if (params.get('method') !== 'pickUserFile') return null
    const raw = sessionStorage.getItem(STORAGE_KEY)
    sessionStorage.removeItem(STORAGE_KEY)
    const url = new URL(location.href)
    for (const name of ['method', 'state', 'status', 'appName', 'error', 'path']) url.searchParams.delete(name)
    history.replaceState(history.state, '', url)
    try {
      const pending = raw ? JSON.parse(raw) : null
      if (!pending || Date.now() - pending.time > 600000 || pending.state !== params.get('state') || params.get('appName') !== 'kimicode-fnos') {
        throw new Error('无法核对飞牛文件授权，请重新选择。')
      }
      if (params.get('status') !== 'success') throw new Error('飞牛文件选择未完成，请重试。')
      const value = JSON.parse(params.get('path') || '[]')
      const path = Array.isArray(value) ? value[0] : null
      if (typeof path !== 'string' || !path.startsWith('/')) throw new Error('没有收到 NAS 文件路径。')
      return path
    } catch (error) {
      notify(error instanceof Error ? error.message : '无法读取飞牛文件授权结果。')
      return null
    }
  }

  async function waitForUploadInput() {
    for (let attempt = 0; attempt < 300; attempt++) {
      const input = document.querySelector('input.file-input-hidden[type="file"]')
      if (input && !document.querySelector('.gload')) return input
      await new Promise(resolve => window.setTimeout(resolve, 100))
    }
    return null
  }

  async function waitForAttachment(name, previous) {
    for (let attempt = 0; attempt < 300; attempt++) {
      const attached = [...document.querySelectorAll('[data-attachment-name]')].some(node =>
        !previous.has(node) && node.getAttribute('data-attachment-name') === name && node.getClientRects().length > 0
      )
      if (attached) return true
      await new Promise(resolve => window.setTimeout(resolve, 100))
    }
    return false
  }

  async function addNasFile(path) {
    if (uploading) return
    uploading = true
    render()
    try {
      const response = await fetch(`${BASE}api/plugin/fnos/file`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ path }),
      })
      if (!response.ok) {
        const data = await response.json().catch(() => ({}))
        throw new Error(data.error || '文件不在当前飞牛工作区内，或文件类型不受支持。')
      }
      const input = await waitForUploadInput()
      if (!input) throw new Error('当前会话尚未就绪，请先确认工作区信任状态后重试。')
      const blob = await response.blob()
      const file = new File([blob], path.split('/').pop() || 'nas-file', { type: blob.type || 'application/octet-stream' })
      const transfer = new DataTransfer()
      transfer.items.add(file)
      const previous = new Set(document.querySelectorAll('[data-attachment-name]'))
      input.files = transfer.files
      input.dispatchEvent(new Event('change', { bubbles: true }))
      if (!await waitForAttachment(file.name, previous)) {
        throw new Error(`${file.name} 尚未添加成功，请查看工作台提示后重试。`)
      }
      notify(`已将 ${file.name} 添加到当前消息。`)
    } catch (error) {
      notify(error instanceof Error ? error.message : '无法添加 NAS 文件。')
    } finally {
      uploading = false
      render()
    }
  }

  loadState().then(() => {
    if (selected) return addNasFile(selected)
  })
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) void loadState()
  })
  new MutationObserver(records => {
    const pluginOnly = records.every(record =>
      [...record.addedNodes, ...record.removedNodes].every(node =>
        node instanceof Element && node.matches('.fnos-workspace,.fnos-nas-button,.fnos-notice')
      )
    )
    if (!pluginOnly) render()
  }).observe(document.documentElement, { childList: true, subtree: true })
})()
