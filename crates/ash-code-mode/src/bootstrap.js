(code, catalog, [submit, publish, attach, save, read, send], scheduled = false) => {
  const AsyncFunction = (async () => {}).constructor
  const parameters = scheduled
    ? ['tools', 'ALL_TOOLS', 'text', 'store', 'load', 'exit', 'notify']
    : ['tools', 'ALL_TOOLS', 'text', 'image', 'store', 'load', 'exit', 'notify', 'background']
  const program = new AsyncFunction(...parameters, code)
  const ALL_TOOLS = JSON.parse(catalog)
  const tools = Object.create(null)
  const pending = new Map()
  for (const { name } of ALL_TOOLS) {
    tools[name] = (input = {}) => new Promise((resolve, reject) => {
      const id = submit(name, JSON.stringify(input))
      pending.set(id, { resolve, reject })
    })
  }
  const settle = (id, ok, payload) => {
    const { resolve, reject } = pending.get(id)
    pending.delete(id)
    if (ok) resolve(JSON.parse(payload))
    else reject(new Error(payload))
  }
  const format = value => typeof value === 'string' ? value : String(JSON.stringify(value))
  const text = value => publish(format(value))
  const notify = value => send(format(value))
  const store = (key, value) => save(key, JSON.stringify(value))
  const load = key => {
    const value = read(key)
    return value == null ? undefined : JSON.parse(value)
  }
  const image = value => {
    if (value?.Image) return attach(JSON.stringify(value))
    if (typeof value === 'string') return attach(value)
    if (typeof value?.image_url === 'string') return attach(value.image_url)
    if (typeof value?.data === 'string') return attach('data:' + value.mimeType + ';base64,' + value.data)
    throw new TypeError('image expects an image attachment or a base64 data URL')
  }
  const stop = Symbol()
  const exit = () => { throw stop }
  const jobs = []
  let foreground = true
  const background = fn => {
    if (!foreground || typeof fn !== 'function' || jobs.length >= 8)
      throw new TypeError('background expects a callback in the foreground script (up to 8)')
    jobs.push(fn)
  }
  const run = async fn => {
    try { await fn() } catch (err) { if (err !== stop) throw err }
  }
  const start = () => scheduled
    ? program(tools, ALL_TOOLS, text, store, load, exit, notify)
    : program(tools, ALL_TOOLS, text, image, store, load, exit, notify, background)
  const next = () => {
    foreground = false
    if (!jobs.length) return null
    const job = jobs.shift()
    return () => run(job).catch(err => String(err))
  }
  return scheduled ? [run(start), settle] : [run(start), settle, next]
}
