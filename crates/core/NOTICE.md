The HCS / HDV bindings and wrappers in vendor/ are reduced derivatives of
[jlagedo/hyperv-virtiofs](https://github.com/jlagedo/hyperv-virtiofs), retrieved
2026-11-17. Its MIT license is preserved in vendor/LICENSE-hyperv-virtiofs.

Only external-host registration, PCI callback dispatch and the required HCS
operations are retained. Local changes include standalone manifests, raw DLL
imports, configuration-offset validation and BAR-access validation.
