(() => {
  const STORE_KEY = 'kimicode.fnos-pick-result'
  const RESULT_API = location.pathname.startsWith('/app/kimicode/web/')
    ? '/app/kimicode/web/api/plugin/fnos/auth-result'
    : '/app/kimicode/api/plugin/fnos/auth-result' 
  const params = new URLSearchParams(location.search)
  let paths = []
  try {
    const parsed = JSON.parse(params.get('path') || '[]')
    if (Array.isArray(parsed)) paths = parsed.filter(item => typeof item === 'string' && item)
  } catch {}

  const result = {
    status: params.get('status') || '',
    error: params.get('error') || '',
    method: params.get('method') || '',
    appName: params.get('appName') || '',
    state: params.get('state') || '',
    path: paths,
  }
  const payload = {
    type: 'kimicode:fnos-pick-result',
    state: result.state,
    ts: Date.now(),
    search: location.search,
    result,
  }

  try { localStorage.setItem(STORE_KEY, JSON.stringify(payload)) } catch {}
  try {
    fetch(RESULT_API, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ state: result.state, search: location.search }),
      keepalive: true,
    }).catch(() => {})
  } catch {}
  try {
    if (window.opener && !window.opener.closed) window.opener.postMessage(payload, location.origin)
  } catch {}
  try {
    if (window.parent && window.parent !== window) window.parent.postMessage(payload, location.origin)
  } catch {}

  const ok = result.status === 'success' && paths.length > 0
  const message = document.getElementById('fnos-pick-status')
  const close = document.getElementById('fnos-pick-close')
  message.textContent = ok
    ? `已选择 ${paths.length} 个文件，正在返回工作台…`
    : result.status === 'cancel'
      ? '已取消文件选择。'
      : '未完成文件选择，请关闭窗口后重试。'
  close.hidden = false
  close.addEventListener('click', () => window.close())
  window.setTimeout(() => {
    try { window.close() } catch {}
  }, ok ? 600 : 1600)
})()
