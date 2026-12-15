# vmware_exporter

Prometheus exporter for VMware vCenter and standalone ESXi hosts, written in Rust.

It is an independent rewrite of [pryorda/vmware_exporter](https://github.com/pryorda/vmware_exporter) 0.18.4 (no longer
maintained). Metric names, label names, endpoints, CLI flags, the YAML layout and the `VSPHERE_*` environment variables
are the same, so existing Prometheus scrape configs, alerts and dashboards keep working. The internals are different:
one reusable authenticated session per target, async I/O, typed parsing of the vSphere responses, and a failing collector
no longer blanks the whole scrape.

- Single static binary / `scratch` container, no runtime dependencies
- vSphere **6.5 and newer** (see [Status](#status))
- 95 metric families, plus a few `vmware_exporter_*` self-metrics

## Run

```bash
docker run --rm -p 9272:9272 \
  -e VSPHERE_HOST=vcenter.example.com -e VSPHERE_USER=readonly@vsphere.local -e VSPHERE_PASSWORD=... \
  -e VSPHERE_IGNORE_SSL=True \
  ghcr.io/ioxorg/vmware_exporter:latest
curl 'localhost:9272/metrics'
```

Images (`linux/amd64`, `linux/arm64`) are published to GitHub Container Registry by `.github/workflows/publish-image.yml`:
`:edge` from the default branch, and `:1.2.3`, `:1.2`, `:latest` for every `v*` tag. With Docker Compose, copy
`config.example.yml` to `config.yml`, put `VSPHERE_PASSWORD=...` in `.env` and run `docker compose up -d`
(`docker compose up --build` builds the image locally instead).

or from source: `cargo run --release -p vmware-exporter -- -c config.yml` (start from `config.example.yml`).

| Endpoint | |
| --- | --- |
| `/metrics` | Prometheus text. Query: `section` (default `default`, unknown falls back to `default`), `target` or `vsphere_host` (used when the section has no `vsphere_host`) |
| `/healthz` | `200 Server is UP` |
| `/` | HTML index |

A failed scrape returns a non-200 status with a one-line body (`# Collection failed`), never a stack trace. If only some
collectors fail you still get `200` with the rest, and `vmware_exporter_scrape_success 0`.

### CLI

`-c/--config FILE` · `-a/--address` (default all interfaces) · `-p/--port` (default `9272`) · `-l/--loglevel` (`INFO`, `DEBUG`) · `-v/--version`

Additional, optional: `--merge-env` (environment variables override values of the config file) and `--fixed-metric-names`
(see below). `RUST_LOG` overrides `-l`.

## Configuration

Same as upstream. Use either a file **or** environment variables (with `--merge-env` both, environment wins).

```yaml
default:
  vsphere_host: vcenter.example.com   # optional: otherwise ?target=
  vsphere_user: readonly@vsphere.local
  vsphere_password: secret
  ignore_ssl: false
  specs_size: 5000                    # entities per performance query
  fetch_custom_attributes: false
  fetch_tags: false
  fetch_alarms: false
  collect_only: {vms: true, vmguests: true, datastores: true, hosts: true, snapshots: true}
  allowed_targets: []                 # new: restrict ?target= (empty = any, like upstream)
  scrape_timeout: 30                  # new: seconds for the whole scrape
  cache_ttl: 0                        # new: serve a finished scrape again for N seconds (0 = off)
  metadata_ttl: 300                   # new: keep hierarchy, custom field and alarm names for N seconds
  # new: default = all 24 of each; [] disables that kind (the bundled dashboards then show "No data")
  # vm_perf_counters: [cpu.usagemhz.average, mem.usage.average]
  # host_perf_counters: [cpu.usagemhz.average, mem.active.average]

esx:
  vsphere_host: esx1.example.com
  vsphere_user: root
  vsphere_password: secret
  ignore_ssl: true
  collect_only: {vms: false}
```

Select a section with `?section=esx`. Environment: `VSPHERE_{HOST,USER,PASSWORD,SPECS_SIZE,IGNORE_SSL,FETCH_CUSTOM_ATTRIBUTES,FETCH_TAGS,FETCH_ALARMS,COLLECT_{HOSTS,DATASTORES,VMS,VMGUESTS,SNAPSHOTS}}`
for `default`, and `VSPHERE_<SECTION>_*` for more sections (a section exists when `VSPHERE_<SECTION>_USER` is set). Booleans
are `true` (any case) or anything else for false. New: `*_ALLOWED_TARGETS`, `*_VM_PERF_COUNTERS` and `*_HOST_PERF_COUNTERS` (comma
separated; an empty value disables that kind), `*_SCRAPE_TIMEOUT`, `*_CACHE_TTL`, `*_METADATA_TTL` (seconds).

Valid counters are the 24 per kind listed in `crates/domain/src/perf.rs`; anything else is rejected at startup.

### Prometheus

```yaml
- job_name: vmware_vcenter
  metrics_path: /metrics
  static_configs:
    - targets: [vcenter01.example.com, vcenter02.example.com]
  relabel_configs:
    - source_labels: [__address__]
      target_label: __param_target
    - source_labels: [__param_target]
      target_label: instance
    - target_label: __address__
      replacement: exporter.example.com:9272
```

### Reducing the load on vCenter

Every scrape reads the properties of all VMs, hosts and datastores and asks for real-time performance samples, which vCenter
serves by querying the ESXi hosts. In order of effect:

1. **Scrape every 60 s or more** (real-time samples only change every 20 s) and point one Prometheus at the exporter, not several.
2. **`cache_ttl`** (for example 30 to 60): a finished scrape is served again without contacting vSphere, and simultaneous
   requests for the same target always share one scrape. `vmware_exporter_cache_age_seconds` shows how old the answer is.
   Failed scrapes are never replayed from the cache.
3. **`vm_perf_counters` / `host_perf_counters`**: query only the counters your dashboards use. Fewer counters mean smaller
   `QueryPerf` requests and fewer series. **A panel whose counter is not listed shows "No data"**.
4. **`collect_only`**: switch off `vmguests`, `snapshots`, `hosts` or `datastores` if you do not use them.
5. **`metadata_ttl`** (default 300): the datacenter/cluster tree, host names, custom field names and alarm names are read once per
   TTL, not once per collector and scrape. This alone removed about 48% of the SOAP calls of a steady-state scrape in the
   fixture tests (25 to 13). New hosts are noticed immediately: a VM on an unknown host refreshes the cache.
6. Use a read-only account limited to the inventory you need.

### Security

- The section's credentials are sent to whatever host `?target=` names. Anyone who can reach the exporter can make it
  authenticate against any server. Set `allowed_targets` on sections without a fixed `vsphere_host`, and do not expose the
  port publicly.
- Passwords and session tokens are never logged (`Debug`/`Display` are redacted); errors returned over HTTP are generic.
- Use a read-only vSphere role. Hardware sensors and alarms need no write privileges.

## Metrics

The 95 families follow upstream (names, types, label sets); the catalog is in `crates/domain/src/catalog.rs`. Highlights:

- Labels: VM `vm_name, ds_name, host_name, dc_name, cluster_name`; datastore `ds_name, dc_name, ds_cluster`; host
  `host_name, dc_name, cluster_name`. `tags` and custom-attribute labels are added when enabled (custom attributes sorted).
- The upstream typos `vmware_datastore_uncommited_size` and `vmware_datastore_provisoned_size` are kept. `--fixed-metric-names`
  renames them to `uncommitted` / `provisioned`.
- Self-metrics: `vmware_exporter_build_info{version}`, `vmware_exporter_scrape_success`, `vmware_exporter_scrape_duration_seconds`,
  `vmware_exporter_collector_success{collector}`, `vmware_exporter_collector_duration_seconds{collector}`,
  `vmware_exporter_cache_age_seconds` (collectors: `vms`,
  `vm_perf`, `hosts`, `host_perf`, `datastores`, `tags`).

### Differences from upstream

Bug fixes worth knowing: sensors whose name contains a comma are no longer dropped; performance series always carry the same
labels as the VM/host series; one failing collector no longer fails the scrape; datastores with equal names in different
datacenters no longer collide. Opt-in additions: `--merge-env`, `--fixed-metric-names`, `allowed_targets`, `cache_ttl`,
`metadata_ttl`, `vm_perf_counters` / `host_perf_counters`.

## Alerts and dashboards

[`dashboards/overview.json`](dashboards/overview.json) is new: **VMware Overview - Four Golden Signals** for the whole estate
(filters: datacenter, cluster; both default to All, so it also works without clusters). It has 43 panels in four rows:

| Signal | Panels |
| --- | --- |
| Latency | worst VM CPU ready, disk latency, host memory latency and CPU co-stop; avg/p95/max over time; top 10 VMs by CPU ready and disk latency |
| Traffic | VM and host network and disk throughput; top 10 VMs by network and disk |
| Errors | hosts not connected, inaccessible datastores, sensors not green, maintenance, old snapshots, network errors and drops, alarms |
| Saturation | CPU, memory and datastore usage gauges, datastore over-provisioning, per-host CPU and memory, fullest datastores, ballooning and swapping |

It only uses metrics of this exporter and needs the VM and host performance counters its panels query (all 24 of each by default).
Alarm panels need `fetch_alarms: true`; the snapshot panels need `collect_only.snapshots`.

[`alerts/vmware.rules.yml`](alerts/vmware.rules.yml) is the upstream rule file, unchanged. Known upstream problem: alert
`VMWarnNumberSnapshots` (`vmware_vm_snapshots < 3`) fires for VMs with fewer than three snapshots.

## Status

Tested against the [`vmware/vcsim`](https://github.com/vmware/govmomi/tree/main/vcsim) simulator (reports vSphere 6.5), recorded
SOAP/REST fixtures, and real vCenter servers: **vSphere 7.0 U2 and newer** (verified) and 6.7 (ESXi 6.7.0).

Not verified on real infrastructure: vSphere 8.x, the `/api` tagging API (`fetch_tags: true`) unless you confirm it on your
setup, and non-zero alarms, numeric sensors with units and custom attribute values. Reports from other versions are welcome.

## Development

```bash
cargo fmt --check && cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --locked                       # unit, fixture and mock-server tests, no network
docker run -d -p 8989:8989 vmware/vcsim -l 0.0.0.0:8989 -vm 3 -host 2 -ds 2 -cluster 1 -username user -password pass
VCSIM_TARGET=https://127.0.0.1:8989 cargo test --workspace --locked   # + simulator integration tests
cargo llvm-cov --workspace --locked --fail-under-lines 80
```

Layout (`rust-ddd-tdd`): `crates/domain` (pure model, metric catalog, ports) → `crates/application` (scrape use case) →
`crates/infrastructure` (SOAP client, REST tags, config, encoder) → `crates/exporter` (binary). `/metrics` output is
snapshot-tested with `insta` (`INSTA_UPDATE=always` to accept changes). `scripts/compat_diff.py` compares two expositions.

## License

BSD 3-Clause, see [LICENSE](LICENSE) and [NOTICE](NOTICE). Based on the contract of
[pryorda/vmware_exporter](https://github.com/pryorda/vmware_exporter) (© 2017 Remi Verchere); no upstream code was copied.
