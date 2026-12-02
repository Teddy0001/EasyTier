// HTTP implementation of the shared `Api.RemoteClient` interface.
// Each method maps 1:1 to a bridge endpoint that forwards to the local
// easytier-core rpc-portal via ApplicationClient (see web-lite bridge).
import { Api, NetworkTypes } from 'easytier-frontend-lib'

async function call<T>(method: string, body?: unknown): Promise<T> {
  const r = await fetch('/api/' + method, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body ?? {}),
  })
  const text = await r.text()
  if (!r.ok) {
    let msg = text
    try { msg = JSON.parse(text).error ?? text } catch { /* keep raw */ }
    throw new Error(msg || ('HTTP ' + r.status))
  }
  return (text ? JSON.parse(text) : undefined) as T
}

// Normalize a form-level NetworkConfig into the proto JSON the backend expects
// (drops fields the proto does not declare). Mirrors the official
// WebRemoteClient, which always calls toBackendNetworkConfig first.
const toBackend = (c: NetworkTypes.NetworkConfig) => NetworkTypes.toBackendNetworkConfig(c)

export class HttpRemoteClient implements Api.RemoteClient {
  async validate_config(config: NetworkTypes.NetworkConfig) {
    return call<Api.ValidateConfigResponse>('validate_config', { config: toBackend(config) })
  }
  async run_network(config: NetworkTypes.NetworkConfig, save: boolean) {
    await call('run_network', { config: toBackend(config), save })
  }
  async get_network_info(inst_id: string) {
    const r = await call<Api.CollectNetworkInfoResponse>('get_network_info', { inst_id })
    return (r as any).info?.map?.[inst_id]
  }
  async get_vpn_portal_info(inst_id: string) {
    const r = await call<{ vpn_portal_info?: NetworkTypes.VpnPortalInfo }>('get_vpn_portal_info', { inst_id })
    return r.vpn_portal_info ? NetworkTypes.normalizeVpnPortalInfo(r.vpn_portal_info) : undefined
  }
  async add_vpn_portal_client(inst_id: string, client: { name: string; virtual_ip: string; groups: string[] }) {
    await call('patch_vpn_portal_clients', { inst_id, action: 'add', client })
  }
  async remove_vpn_portal_client(inst_id: string, name: string) {
    await call('patch_vpn_portal_clients', { inst_id, action: 'remove', name })
  }
  async clear_vpn_portal_clients(inst_id: string) {
    await call('patch_vpn_portal_clients', { inst_id, action: 'clear' })
  }
  async list_network_instance_ids() {
    return call<Api.ListNetworkInstanceIdResponse>('list_network_instance_ids')
  }
  async delete_network(inst_id: string) {
    await call('delete_network', { inst_id })
  }
  async update_network_instance_state(inst_id: string, disabled: boolean) {
    await call('update_network_instance_state', { inst_id, disabled })
  }
  async save_config(config: NetworkTypes.NetworkConfig) {
    await call('save_config', { config: toBackend(config) })
  }
  async get_network_config(inst_id: string) {
    return NetworkTypes.normalizeNetworkConfig(await call<NetworkTypes.NetworkConfig>('get_network_config', { inst_id }))
  }
  async generate_config(config: NetworkTypes.NetworkConfig) {
    try { return { toml_config: await call<string>('generate_config', { config: toBackend(config) }) } as Api.GenerateConfigResponse }
    catch (e) { return { error: e + '' } as Api.GenerateConfigResponse }
  }
  async parse_config(toml_config: string) {
    try { return { config: NetworkTypes.normalizeNetworkConfig(await call<NetworkTypes.NetworkConfig>('parse_config', { toml_config })) } as Api.ParseConfigResponse }
    catch (e) { return { error: e + '' } as Api.ParseConfigResponse }
  }
  async get_network_metas(instance_ids: string[]) {
    return call<Api.GetNetworkMetasResponse>('get_network_metas', { instance_ids })
  }
}
