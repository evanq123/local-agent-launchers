import {execFile} from 'node:child_process'
import {promisify} from 'node:util'
import {readFile} from 'node:fs/promises'

const execute = promisify(execFile)

function parseCloudPolicy() {
  try {
    const raw = process.env.OPENCODE_HARNESS_CLOUD_POLICY
    if (raw) return JSON.parse(raw)
  } catch {}
  return {mode: 'none', allowed: []}
}

export default {
  id: 'llm.harness-router',
  async setup(context) {
    const cloud = parseCloudPolicy()
    const gateway = await loadGateway(context).catch((err) => {
      console.error(`Local endpoint unavailable (${err?.message || 'error'}).`)
      return null
    })
    const registration = await context.provider.transform(editor => {
      if (cloud.mode !== 'all') {
        const allowed = new Set((cloud.allowed || []).map(x => String(x).toLowerCase()))
        for (const {provider} of editor.list()) {
          if (cloud.mode === 'none' || !allowed.has(String(provider.id || '').toLowerCase())) {
            editor.remove(provider.id)
          }
        }
      }
      if (!gateway) return
      const {catalog, apiKey, models, disableTimeouts} = gateway
      const settings = {provider: 'llm', baseURL: catalog.gateway_url, apiKey}
      const headers = JSON.parse(process.env.OPENCODE_HARNESS_HEADERS || '{}')
      if (disableTimeouts) {
        settings.timeout = false
        settings.headerTimeout = false
        settings.chunkTimeout = false
      }
      editor.add({
        info: {
          id: 'llm',
          name: process.env.OPENCODE_HARNESS_ENDPOINT_NAME || 'Local Endpoint',
          activation: 'enabled',
          package: '@opencode/ai/providers/openai-compatible',
          settings,
          ...(Object.keys(headers).length ? {headers} : {}),
        },
        models,
      })
    })
    return () => registration.dispose()
  },
}

async function loadGateway(context) {
  let catalog
  if (context.options?.catalogFile) {
    catalog = JSON.parse(await readFile(context.options.catalogFile, 'utf8'))
  } else {
    const bin = process.env.OPENCODE_HARNESS_BIN || 'opencode'
    const picked = process.env.LLM_PICKED_MODEL
    const args = picked ? ['--router-catalog', picked] : ['--router-catalog']
    if (picked && process.env.OPENCODE_HARNESS_MANUAL_MODEL === 'true') args.push('--allow-unknown-model')
    if (process.env.OPENCODE_HARNESS_UMBRELLA === 'true') args.unshift('opencode')
    const {stdout} = await execute(bin, args, {
      env: process.env,
      timeout: 30000,
      maxBuffer: 8 * 1024 * 1024,
    })
    catalog = JSON.parse(stdout)
  }
  const explicit = catalog.source === 'explicit' && catalog.gateway_status === 'unverified' &&
    process.env.OPENCODE_HARNESS_MANUAL_MODEL === 'true' &&
    catalog.models?.length === 1 && catalog.models[0].id === process.env.LLM_PICKED_MODEL
  if (catalog.gateway_status !== 'ready' && !explicit) throw new Error('Endpoint is unavailable')
  // A cached or externally supplied catalog cannot choose where to send the key.
  const endpoint = process.env.LLM_GATEWAY_URL
  if (!endpoint || typeof catalog.gateway_url !== 'string' ||
      catalog.gateway_url.replace(/\/+$/, '') !== endpoint) {
    throw new Error('Catalog does not match the selected endpoint')
  }
  catalog.gateway_url = endpoint
  const apiKey = process.env.LLM_GATEWAY_API_KEY || 'local-no-key'
  const disableTimeouts = process.env.OPENCODE_HARNESS_DISABLE_TIMEOUTS !== '0'
  const allowChatTemplate = process.env.OPENCODE_HARNESS_REASONING_TRANSPORT !== 'none'
    && process.env.OPENCODE_HARNESS_REASONING_TRANSPORT !== 'openai-effort'

  const models = (catalog.models || [])
    .filter(m => m.catalog_visible !== false || m.id === process.env.LLM_PICKED_MODEL)
    .filter(m => m.stale !== true && m.available !== false && (m.kind || 'generation') === 'generation')
    .map(m => {
      const variants = []
      for (const [effort, option] of Object.entries(m.reasoning?.options || {})) {
        if (allowChatTemplate && option?.chat_template_kwargs) {
          variants.push({id: effort, body: {chat_template_kwargs: option.chat_template_kwargs}})
        } else {
          variants.push({id: effort, body: {reasoning_effort: effort}})
        }
      }
      const modalities = Array.isArray(m.input_modalities)
        ? m.input_modalities.filter(x => ['text', 'image', 'pdf'].includes(x))
        : ['text']
      return {
        id: m.id,
        modelID: m.id,
        providerID: 'llm',
        name: typeof m.name === 'string' && !/[\x00-\x1f\x7f-\x9f]/u.test(m.name) && m.name.trim() || m.id,
        capabilities: {
          tools: true,
          input: modalities.length ? modalities : ['text'],
          output: ['text'],
        },
        limit: {context: m.context_window || 131072, output: m.max_output_tokens || 16384},
        time: {released: 0},
        cost: [],
        status: 'active',
        enabled: true,
        variants,
      }
    })
  return {catalog, apiKey, models, disableTimeouts}
}
