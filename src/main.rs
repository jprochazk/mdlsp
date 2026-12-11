mod markdown;
mod position;
mod resolve;

use std::collections::HashMap;
use std::error::Error;
use std::path::PathBuf;

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, Notification as _,
};
use lsp_types::request::{
    DocumentSymbolRequest, GotoDefinition, Request as _, WorkspaceSymbolRequest,
};
use lsp_types::{
    DocumentSymbol, DocumentSymbolResponse, GotoDefinitionResponse, InitializeParams, Location,
    OneOf, ServerCapabilities, SymbolInformation, SymbolKind, TextDocumentContentChangeEvent,
    TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions,
    WorkspaceSymbolResponse,
};

use crate::markdown::link_at_offset;
use crate::position::Encoding;
use crate::resolve::{OpenDocument, normalize_path, resolve_definition, uri_to_path};

struct Server {
    encoding: Encoding,
    workspace_roots: Vec<PathBuf>,
    open_docs: HashMap<String, OpenDocument>,
}

impl Server {
    fn new(encoding: Encoding, workspace_roots: Vec<PathBuf>) -> Self {
        Self {
            encoding,
            workspace_roots,
            open_docs: HashMap::new(),
        }
    }

    fn handle_notification(&mut self, notif: Notification) {
        match notif.method.as_str() {
            DidOpenTextDocument::METHOD => {
                if let Ok(params) =
                    serde_json::from_value::<lsp_types::DidOpenTextDocumentParams>(notif.params)
                {
                    let key = params.text_document.uri.as_str().to_string();
                    let doc = OpenDocument::new(params.text_document.uri, params.text_document.text);
                    self.open_docs.insert(key, doc);
                }
            }
            DidChangeTextDocument::METHOD => {
                if let Ok(params) =
                    serde_json::from_value::<lsp_types::DidChangeTextDocumentParams>(notif.params)
                    && let Some(doc) = self.open_docs.get_mut(params.text_document.uri.as_str())
                {
                    let mut text = doc.text.clone();
                    for change in params.content_changes {
                        apply_content_change(&mut text, change, self.encoding);
                    }
                    doc.update(text);
                }
            }
            DidCloseTextDocument::METHOD => {
                if let Ok(params) =
                    serde_json::from_value::<lsp_types::DidCloseTextDocumentParams>(notif.params)
                {
                    self.open_docs.remove(params.text_document.uri.as_str());
                }
            }
            _ => {}
        }
    }

    fn handle_request(&self, req: Request) -> Response {
        match req.method.as_str() {
            GotoDefinition::METHOD => match serde_json::from_value(req.params) {
                Ok(params) => ok_response(req.id, self.goto_definition(params)),
                Err(err) => invalid_params_response(req.id, err),
            },
            DocumentSymbolRequest::METHOD => match serde_json::from_value(req.params) {
                Ok(params) => ok_response(req.id, self.document_symbols(params)),
                Err(err) => invalid_params_response(req.id, err),
            },
            WorkspaceSymbolRequest::METHOD => match serde_json::from_value(req.params) {
                Ok(params) => ok_response(req.id, self.workspace_symbols(params)),
                Err(err) => invalid_params_response(req.id, err),
            },
            _ => Response::new_err(
                req.id,
                lsp_server::ErrorCode::MethodNotFound as i32,
                format!("unsupported method: {}", req.method),
            ),
        }
    }

    fn goto_definition(
        &self,
        params: lsp_types::GotoDefinitionParams,
    ) -> Option<GotoDefinitionResponse> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let doc = self.open_docs.get(uri.as_str())?;
        let offset = doc
            .line_index
            .position_to_offset(&doc.text, pos, self.encoding)?;
        let target = link_at_offset(&doc.text, offset)?;
        let location = resolve_definition(
            doc,
            &self.open_docs,
            &self.workspace_roots,
            &target,
            self.encoding,
        )?;
        Some(GotoDefinitionResponse::Scalar(location))
    }

    fn document_symbols(
        &self,
        params: lsp_types::DocumentSymbolParams,
    ) -> Option<DocumentSymbolResponse> {
        let doc = self.open_docs.get(params.text_document.uri.as_str())?;
        let symbols = build_document_symbol_tree(doc, self.encoding);
        Some(DocumentSymbolResponse::Nested(symbols))
    }

    fn workspace_symbols(
        &self,
        params: lsp_types::WorkspaceSymbolParams,
    ) -> Option<WorkspaceSymbolResponse> {
        let query_tokens: Vec<String> = params
            .query
            .split_whitespace()
            .map(|t| t.to_lowercase())
            .collect();

        let mut results = Vec::new();
        let mut docs: Vec<&OpenDocument> = self.open_docs.values().collect();
        docs.sort_by(|a, b| a.uri.as_str().cmp(b.uri.as_str()));

        for doc in docs {
            let file_name = doc
                .path
                .as_deref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("");
            let file_name_lower = file_name.to_lowercase();

            // Track parent heading display names so nested headings report their parent container.
            let mut parent_stack: Vec<(u8, &str)> = Vec::new();

            for heading in &doc.headings {
                while let Some((level, _)) = parent_stack.last() {
                    if *level >= heading.level {
                        parent_stack.pop();
                    } else {
                        break;
                    }
                }
                let container_name = parent_stack.last().map(|(_, name)| (*name).to_string());
                parent_stack.push((heading.level, heading.display_name.as_str()));

                if !query_tokens.is_empty() {
                    let haystack = format!(
                        "{} {}",
                        file_name_lower,
                        heading.display_name.to_lowercase()
                    );
                    if !query_tokens
                        .iter()
                        .all(|tok| is_subsequence(tok, &haystack))
                    {
                        continue;
                    }
                }

                let range = doc.line_index.byte_range_to_lsp(
                    &doc.text,
                    heading.heading_range.clone(),
                    self.encoding,
                );
                #[allow(deprecated)]
                results.push(SymbolInformation {
                    name: heading.display_name.clone(),
                    kind: SymbolKind::STRING,
                    tags: None,
                    deprecated: None,
                    location: Location::new(doc.uri.clone(), range),
                    container_name,
                });
            }
        }

        Some(WorkspaceSymbolResponse::Flat(results))
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut chars = haystack.chars();
    for target in needle.chars() {
        if !chars.any(|ch| ch == target) {
            return false;
        }
    }
    true
}

fn build_document_symbol_tree(doc: &OpenDocument, encoding: Encoding) -> Vec<DocumentSymbol> {
    let mut stack: Vec<(u8, DocumentSymbol)> = Vec::new();
    let mut roots: Vec<DocumentSymbol> = Vec::new();

    for heading in &doc.headings {
        let selection_range = doc.line_index.byte_range_to_lsp(
            &doc.text,
            heading.heading_range.clone(),
            encoding,
        );
        let range = doc.line_index.byte_range_to_lsp(
            &doc.text,
            heading.section_range.clone(),
            encoding,
        );
        #[allow(deprecated)]
        let symbol = DocumentSymbol {
            name: heading.display_name.clone(),
            detail: None,
            kind: SymbolKind::STRING,
            tags: None,
            deprecated: None,
            range,
            selection_range,
            children: Some(Vec::new()),
        };

        while let Some((top_level, _)) = stack.last() {
            if *top_level >= heading.level {
                let (_, finished) = stack.pop().unwrap();
                push_symbol(&mut stack, &mut roots, finished);
            } else {
                break;
            }
        }
        stack.push((heading.level, symbol));
    }

    while let Some((_, finished)) = stack.pop() {
        push_symbol(&mut stack, &mut roots, finished);
    }

    roots
}

fn push_symbol(
    stack: &mut [(u8, DocumentSymbol)],
    roots: &mut Vec<DocumentSymbol>,
    symbol: DocumentSymbol,
) {
    if let Some((_, parent)) = stack.last_mut() {
        parent.children.get_or_insert_with(Vec::new).push(symbol);
    } else {
        roots.push(symbol);
    }
}

fn apply_content_change(
    text: &mut String,
    change: TextDocumentContentChangeEvent,
    encoding: Encoding,
) {
    if let Some(range) = change.range {
        let line_index = position::LineIndex::new(text);
        if let (Some(start), Some(end)) = (
            line_index.position_to_offset(text, range.start, encoding),
            line_index.position_to_offset(text, range.end, encoding),
        ) && start <= end
            && end <= text.len()
        {
            text.replace_range(start..end, &change.text);
            return;
        }
    }
    *text = change.text;
}

fn ok_response<T: serde::Serialize>(id: RequestId, result: T) -> Response {
    Response::new_ok(id, serde_json::to_value(result).unwrap_or(serde_json::Value::Null))
}

fn invalid_params_response(id: RequestId, err: serde_json::Error) -> Response {
    Response::new_err(
        id,
        lsp_server::ErrorCode::InvalidParams as i32,
        err.to_string(),
    )
}

fn collect_workspace_roots(params: &InitializeParams) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(folders) = &params.workspace_folders {
        for folder in folders {
            if let Some(path) = uri_to_path(&folder.uri) {
                roots.push(normalize_path(&path));
            }
        }
    }
    #[allow(deprecated)]
    if roots.is_empty()
        && let Some(root_uri) = &params.root_uri
        && let Some(path) = uri_to_path(root_uri)
    {
        roots.push(normalize_path(&path));
    }
    roots
}

fn main() -> Result<(), Box<dyn Error + Send + Sync>> {
    let (connection, io_threads) = Connection::stdio();

    let (init_id, init_params) = connection.initialize_start()?;
    let init_params: InitializeParams = serde_json::from_value(init_params)?;

    let client_encodings = init_params
        .capabilities
        .general
        .as_ref()
        .and_then(|g| g.position_encodings.as_deref());
    let encoding = Encoding::negotiate(client_encodings);
    let workspace_roots = collect_workspace_roots(&init_params);

    let capabilities = ServerCapabilities {
        position_encoding: Some(encoding.to_lsp()),
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::FULL),
                ..Default::default()
            },
        )),
        definition_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        ..Default::default()
    };

    let init_result = serde_json::json!({
        "capabilities": capabilities,
        "serverInfo": {
            "name": env!("CARGO_PKG_NAME"),
            "version": env!("CARGO_PKG_VERSION"),
        }
    });
    connection.initialize_finish(init_id, init_result)?;

    let mut server = Server::new(encoding, workspace_roots);

    for msg in &connection.receiver {
        match msg {
            Message::Request(req) => {
                if connection.handle_shutdown(&req)? {
                    break;
                }
                let resp = server.handle_request(req);
                connection.sender.send(Message::Response(resp))?;
            }
            Message::Notification(notif) => {
                server.handle_notification(notif);
            }
            Message::Response(_) => {}
        }
    }

    io_threads.join()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::Uri;

    #[test]
    fn builds_nested_document_symbols() {
        let uri: Uri = "file:///tmp/doc.md".parse().unwrap();
        let text = "# One\n\n## Two\n\n### Three\n\n## Four\n";
        let doc = OpenDocument::new(uri, text.into());
        let tree = build_document_symbol_tree(&doc, Encoding::Utf8);

        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].name, "# One");
        let h2s = tree[0].children.as_ref().unwrap();
        assert_eq!(h2s.len(), 2);
        assert_eq!(h2s[0].name, "## Two");
        assert_eq!(h2s[1].name, "## Four");
        let h3s = h2s[0].children.as_ref().unwrap();
        assert_eq!(h3s.len(), 1);
        assert_eq!(h3s[0].name, "### Three");
    }

    #[test]
    fn workspace_symbols_only_searches_open_buffers() {
        let mut server = Server::new(Encoding::Utf8, Vec::new());
        let uri1: Uri = "file:///tmp/a.md".parse().unwrap();
        let uri2: Uri = "file:///tmp/b.md".parse().unwrap();
        server.open_docs.insert(
            uri1.as_str().to_string(),
            OpenDocument::new(uri1.clone(), "# Alpha\n\n## Beta\n".into()),
        );
        server.open_docs.insert(
            uri2.as_str().to_string(),
            OpenDocument::new(uri2.clone(), "# Gamma\n".into()),
        );

        let all = server
            .workspace_symbols(lsp_types::WorkspaceSymbolParams {
                query: String::new(),
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .unwrap();
        let WorkspaceSymbolResponse::Flat(items) = all else {
            panic!("expected flat workspace symbols");
        };
        assert_eq!(items.len(), 3);

        let filtered = server
            .workspace_symbols(lsp_types::WorkspaceSymbolParams {
                query: "bet".into(),
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .unwrap();
        let WorkspaceSymbolResponse::Flat(items) = filtered else {
            panic!("expected flat workspace symbols");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "## Beta");
        assert_eq!(items[0].container_name.as_deref(), Some("# Alpha"));
        assert_eq!(items[0].location.uri, uri1);

        let hashes = server
            .workspace_symbols(lsp_types::WorkspaceSymbolParams {
                query: "#".into(),
                work_done_progress_params: Default::default(),
                partial_result_params: Default::default(),
            })
            .unwrap();
        let WorkspaceSymbolResponse::Flat(items) = hashes else {
            panic!("expected flat workspace symbols");
        };
        assert_eq!(items.len(), 3);
    }
}
