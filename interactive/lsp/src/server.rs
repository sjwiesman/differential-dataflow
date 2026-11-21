//! The LSP loop over a connection: documents in full sync, diagnostics on every change, and
//! hover, completion, definition, references, highlights, document symbols and inlay hints on
//! request.

use std::collections::HashMap;
use std::error::Error;

use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::notification::{DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, Notification as _, PublishDiagnostics};
use lsp_types::request::{Completion, DocumentHighlightRequest, DocumentSymbolRequest, GotoDefinition, HoverRequest, InlayHintRequest, References, Request as _};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionOptions, CompletionResponse, Diagnostic, Documentation, DiagnosticSeverity, DocumentHighlight, DocumentSymbol, DocumentSymbolResponse, GotoDefinitionResponse, Hover, HoverContents,
    HoverProviderCapability, InlayHint, InlayHintKind, InlayHintLabel, InlayHintTooltip, Location, MarkupContent, MarkupKind, OneOf, Position, PublishDiagnosticsParams, Range, ServerCapabilities,
    SymbolKind, TextDocumentPositionParams, TextDocumentSyncCapability, TextDocumentSyncKind, Url,
};

use crate::check::Severity;
use crate::complete::ItemKind;
use crate::lines::Lines;
use crate::symbols::Symbol;
use crate::syntax::{DefKind, Span};
use crate::Analysis;

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

struct Doc {
    analysis: Analysis,
    lines: Lines,
}

impl Doc {
    fn new(text: String, previous: Option<&Doc>) -> Self {
        let lines = Lines::new(&text);
        Doc { analysis: Analysis::new(text, previous.map(|p| &p.analysis)), lines }
    }

    fn position(&self, offset: usize) -> Position {
        let (line, character) = self.lines.position(&self.analysis.text, offset);
        Position::new(line, character)
    }

    fn range(&self, span: Span) -> Range {
        Range::new(self.position(span.start), self.position(span.end))
    }

    fn offset(&self, p: Position) -> usize {
        self.lines.offset(&self.analysis.text, p.line, p.character)
    }
}

fn capabilities() -> ServerCapabilities {
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        completion_provider: Some(CompletionOptions { trigger_characters: Some(vec!["|".into(), ":".into()]), ..CompletionOptions::default() }),
        ..ServerCapabilities::default()
    }
}

/// Serve `connection` until the client shuts it down.
pub fn run(connection: Connection) -> Result<()> {
    connection.initialize(serde_json::to_value(capabilities())?)?;
    let mut docs: HashMap<Url, Doc> = HashMap::new();
    for message in &connection.receiver {
        match message {
            Message::Request(request) => {
                if connection.handle_shutdown(&request)? {
                    return Ok(());
                }
                let id = request.id.clone();
                let response = match handle(&docs, request) {
                    Ok(value) => Response::new_ok(id, value),
                    Err(e) => Response::new_err(id, lsp_server::ErrorCode::InternalError as i32, e.to_string()),
                };
                connection.sender.send(Message::Response(response))?;
            }
            Message::Notification(note) => notify(&connection, &mut docs, note)?,
            Message::Response(_) => {}
        }
    }
    Ok(())
}

fn notify(connection: &Connection, docs: &mut HashMap<Url, Doc>, note: Notification) -> Result<()> {
    let uri = match note.method.as_str() {
        DidOpenTextDocument::METHOD => {
            let params: lsp_types::DidOpenTextDocumentParams = serde_json::from_value(note.params)?;
            let doc = Doc::new(params.text_document.text, None);
            docs.insert(params.text_document.uri.clone(), doc);
            params.text_document.uri
        }
        DidChangeTextDocument::METHOD => {
            let params: lsp_types::DidChangeTextDocumentParams = serde_json::from_value(note.params)?;
            let Some(change) = params.content_changes.into_iter().last() else { return Ok(()) };
            let uri = params.text_document.uri;
            let doc = Doc::new(change.text, docs.get(&uri));
            docs.insert(uri.clone(), doc);
            uri
        }
        DidCloseTextDocument::METHOD => {
            let params: lsp_types::DidCloseTextDocumentParams = serde_json::from_value(note.params)?;
            docs.remove(&params.text_document.uri);
            publish(connection, params.text_document.uri, Vec::new())?;
            return Ok(());
        }
        _ => return Ok(()),
    };
    let doc = &docs[&uri];
    let diagnostics = doc
        .analysis
        .diags
        .iter()
        .map(|d| Diagnostic {
            range: doc.range(d.span),
            severity: Some(match d.severity {
                Severity::Error => DiagnosticSeverity::ERROR,
                Severity::Warning => DiagnosticSeverity::WARNING,
                Severity::Info => DiagnosticSeverity::INFORMATION,
            }),
            source: Some("ddir".into()),
            message: d.message.clone(),
            ..Diagnostic::default()
        })
        .collect();
    publish(connection, uri, diagnostics)
}

fn publish(connection: &Connection, uri: Url, diagnostics: Vec<Diagnostic>) -> Result<()> {
    let params = PublishDiagnosticsParams { uri, diagnostics, version: None };
    connection.sender.send(Message::Notification(Notification::new(PublishDiagnostics::METHOD.into(), params)))?;
    Ok(())
}

fn params<P: serde::de::DeserializeOwned>(request: Request) -> Result<P> {
    Ok(serde_json::from_value(request.params)?)
}

/// The document `tdp` names, and the binding at its position, as the binding's first definition.
fn binding_at<'a>(docs: &'a HashMap<Url, Doc>, tdp: &TextDocumentPositionParams) -> Option<(&'a Doc, usize)> {
    let doc = docs.get(&tdp.text_document.uri)?;
    let (_, def) = doc.analysis.resolved.at(&doc.analysis.outline, doc.offset(tdp.position))?;
    Some((doc, def))
}

fn handle(docs: &HashMap<Url, Doc>, request: Request) -> Result<serde_json::Value> {
    let null = serde_json::Value::Null;
    match request.method.as_str() {
        HoverRequest::METHOD => {
            let p: lsp_types::HoverParams = params(request)?;
            let tdp = p.text_document_position_params;
            let Some(doc) = docs.get(&tdp.text_document.uri) else { return Ok(null) };
            let Some((span, text)) = crate::hover::hover(&doc.analysis, doc.offset(tdp.position)) else { return Ok(null) };
            let hover = Hover {
                contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value: text }),
                range: Some(doc.range(span)),
            };
            Ok(serde_json::to_value(hover)?)
        }
        GotoDefinition::METHOD => {
            let p: lsp_types::GotoDefinitionParams = params(request)?;
            let tdp = p.text_document_position_params;
            let Some((doc, def)) = binding_at(docs, &tdp) else { return Ok(null) };
            let a = &doc.analysis;
            let uri = tdp.text_document.uri;
            let locations: Vec<Location> =
                a.resolved.definitions(&a.outline, def).iter().map(|&d| Location::new(uri.clone(), doc.range(a.outline.defs[d].span))).collect();
            Ok(serde_json::to_value(GotoDefinitionResponse::Array(locations))?)
        }
        References::METHOD => {
            let p: lsp_types::ReferenceParams = params(request)?;
            let tdp = p.text_document_position;
            let Some((doc, def)) = binding_at(docs, &tdp) else { return Ok(null) };
            let a = &doc.analysis;
            let uri = tdp.text_document.uri;
            let defs = a.resolved.definitions(&a.outline, def);
            let locations: Vec<Location> = a
                .resolved
                .references(&a.outline, def)
                .into_iter()
                .filter(|span| p.context.include_declaration || !defs.iter().any(|&d| a.outline.defs[d].span == *span))
                .map(|span| Location::new(uri.clone(), doc.range(span)))
                .collect();
            Ok(serde_json::to_value(locations)?)
        }
        DocumentHighlightRequest::METHOD => {
            let p: lsp_types::DocumentHighlightParams = params(request)?;
            let Some((doc, def)) = binding_at(docs, &p.text_document_position_params) else { return Ok(null) };
            let a = &doc.analysis;
            let highlights: Vec<DocumentHighlight> =
                a.resolved.references(&a.outline, def).into_iter().map(|span| DocumentHighlight { range: doc.range(span), kind: None }).collect();
            Ok(serde_json::to_value(highlights)?)
        }
        DocumentSymbolRequest::METHOD => {
            let p: lsp_types::DocumentSymbolParams = params(request)?;
            let Some(doc) = docs.get(&p.text_document.uri) else { return Ok(null) };
            let symbols = crate::symbols::symbols(&doc.analysis).into_iter().map(|s| document_symbol(doc, s)).collect();
            Ok(serde_json::to_value(DocumentSymbolResponse::Nested(symbols))?)
        }
        InlayHintRequest::METHOD => {
            let p: lsp_types::InlayHintParams = params(request)?;
            let Some(doc) = docs.get(&p.text_document.uri) else { return Ok(null) };
            let range = Span::new(doc.offset(p.range.start), doc.offset(p.range.end));
            let hints: Vec<InlayHint> = crate::inlay::hints(&doc.analysis, range)
                .into_iter()
                .map(|h| InlayHint {
                    position: doc.position(h.at),
                    label: InlayHintLabel::String(h.label),
                    kind: Some(InlayHintKind::TYPE),
                    text_edits: None,
                    tooltip: h.tooltip.map(InlayHintTooltip::String),
                    padding_left: Some(false),
                    padding_right: Some(false),
                    data: None,
                })
                .collect();
            Ok(serde_json::to_value(hints)?)
        }
        Completion::METHOD => {
            let p: lsp_types::CompletionParams = params(request)?;
            let tdp = p.text_document_position;
            let Some(doc) = docs.get(&tdp.text_document.uri) else { return Ok(null) };
            let items: Vec<CompletionItem> = crate::complete::complete(&doc.analysis, doc.offset(tdp.position))
                .into_iter()
                .map(|item| CompletionItem {
                    kind: Some(match item.kind {
                        ItemKind::Binding | ItemKind::Param => CompletionItemKind::VARIABLE,
                        ItemKind::Scope => CompletionItemKind::MODULE,
                        ItemKind::Operator | ItemKind::Function => CompletionItemKind::FUNCTION,
                        ItemKind::Word => CompletionItemKind::OPERATOR,
                        ItemKind::Keyword => CompletionItemKind::KEYWORD,
                        ItemKind::Shape => CompletionItemKind::TYPE_PARAMETER,
                    }),
                    detail: item.detail,
                    documentation: item.doc.map(Documentation::String),
                    sort_text: Some(item.sort),
                    label: item.label,
                    ..CompletionItem::default()
                })
                .collect();
            Ok(serde_json::to_value(CompletionResponse::Array(items))?)
        }
        _ => Err(format!("unsupported request {}", request.method).into()),
    }
}

#[allow(deprecated)]
fn document_symbol(doc: &Doc, s: Symbol) -> DocumentSymbol {
    let kind = match s.kind {
        DefKind::Let if s.source => SymbolKind::FIELD,
        DefKind::Let | DefKind::Set | DefKind::Var | DefKind::Param => SymbolKind::VARIABLE,
        DefKind::Output => SymbolKind::EVENT,
        DefKind::Type => SymbolKind::ENUM,
        DefKind::Scope => SymbolKind::NAMESPACE,
    };
    let children = s.children.into_iter().map(|c| document_symbol(doc, c)).collect::<Vec<_>>();
    DocumentSymbol {
        name: s.name,
        detail: s.detail,
        kind,
        tags: None,
        deprecated: None,
        range: doc.range(s.span),
        selection_range: doc.range(s.selection),
        children: if children.is_empty() { None } else { Some(children) },
    }
}
