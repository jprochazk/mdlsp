# mdlsp

Minimal Markdown language server in Rust.

## Features

- **Go to definition (`textDocument/definition`):** Resolves links on demand relative to the current document's directory without requiring a workspace root or project index. Supports inline links, reference links, reference definitions, images, `[[wiki-links]]`, `#heading` anchors (GitHub-style slugs), `#L<line>` anchors, and `:line[:col]` suffixes.
- **Document and workspace symbols (`textDocument/documentSymbol`, `workspace/symbol`):** Indexes headings from open editor buffers only (`didOpen`, `didChange`, `didClose`) and never scans files on disk.
