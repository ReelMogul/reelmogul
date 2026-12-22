# ReelMogul Open Format Specifications

This directory holds the open, versioned data schemas and archive format specifications for ReelMogul interoperability:

- **`.rmproject`** — Portable project archive (manifest-only or self-contained with pinned dependency closure and SHA-256 content-addressed blobs).
- **`.rmlibrary`** — Portable, data-only Library element package (characters, voices, costumes, locations, props, styles, and attribution/license metadata).
- **Verb wire form** (`rmverbs.schema.json`): The documents a client and a service exchange to do one of the studio's verbs (request, result or accepted job, job status, error). Documents only: transport and sign-in are not specified.

## License

Everything in `specs/` is dual-licensed under your choice of:

- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

This permissive license is intentionally separate from the GPLv3 license of ReelMogul Studio so that creators, studios, and third-party tools can build compatible assets and software freely.
