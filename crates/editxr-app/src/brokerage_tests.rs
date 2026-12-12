    // mutant: M1051-outline-route-bypass - the live IPC host returns bare reducer JSON without descriptor metadata.
    // traceability: F-024-EVT-01 - admitted DocumentOutline reads use the live ContextBroker outline adapter.
    #[cfg(unix)]
    #[allow(clippy::too_many_lines)]
    #[test]
    fn brokerage_outline_uses_context_broker_at_ipc_host() {
        use editxr_core::command::RpcRequest;
        use editxr_document::ClientId;
        use editxr_ipc::{json::JsonValue, IpcRequest};
        use std::sync::mpsc;

        let source = "# Anchor\nbody must stay private\n## Child\nmore private text\n";
        let (mut app, _dir) = create_test_app(source);
        let workspace = app
            .editor_state
            .workspace_id()
            .unwrap_or("default")
            .to_owned();
        let (sink, inbox) = mpsc::sync_channel(1);
        app.attach_ipc(crate::ipc_host::IpcHost::new(None, inbox));
        let (reply, answer) = mpsc::sync_channel(1);
        sink.try_send(IpcRequest {
            client_id: ClientId("brokerage-outline-client".into()),
            request_id: "outline-1".into(),
            request: RpcRequest::DocumentOutline,
            reply,
        })
        .expect("queue outline request");

        app.drain_ipc_requests();
        let body = answer.try_recv().expect("outline response");
        let response = JsonValue::parse(&body).expect("JSON outline response");
        let descriptor = response.get("descriptor").expect("ContextBroker descriptor");
        assert_eq!(
            response.get("workspace_id").and_then(JsonValue::as_str),
            descriptor.get("workspace").and_then(JsonValue::as_str)
        );
        assert_eq!(
            response.get("workspace_id").and_then(JsonValue::as_str),
            Some(workspace.as_str())
        );
        assert_eq!(
            response.get("revision").and_then(JsonValue::as_u64),
            descriptor.get("revision").and_then(JsonValue::as_u64)
        );
        let heading_ids = response
            .get("headings")
            .and_then(JsonValue::as_array)
            .expect("headings")
            .iter()
            .filter_map(|heading| heading.get("block_id").and_then(JsonValue::as_str))
            .collect::<Vec<_>>();
        let descriptor_ids = descriptor
            .get("block_ids")
            .and_then(JsonValue::as_array)
            .expect("descriptor block IDs")
            .iter()
            .filter_map(JsonValue::as_str)
            .collect::<Vec<_>>();
        assert_eq!(heading_ids, descriptor_ids);
        assert_eq!(
            descriptor.get("completeness").and_then(JsonValue::as_str),
            Some("outline_only")
        );
        assert_eq!(
            descriptor.get("total_bytes").and_then(JsonValue::as_u64),
            Some(("Anchor".len() + 8 + "Child".len() + 8) as u64)
        );
        assert_eq!(
            descriptor.get("is_truncated").and_then(JsonValue::as_bool),
            Some(false)
        );
        assert!(!body.contains("body must stay private"));
    }

    #[cfg(unix)]
    fn request_live_outline(app: &mut EditorApp, client: &str) -> editxr_ipc::json::JsonValue {
        use editxr_core::command::RpcRequest;
        use editxr_document::ClientId;
        use editxr_ipc::{json::JsonValue, IpcRequest};
        use std::sync::mpsc;

        let (sink, inbox) = mpsc::sync_channel(1);
        app.attach_ipc(crate::ipc_host::IpcHost::new(None, inbox));
        let (reply, answer) = mpsc::sync_channel(1);
        sink.try_send(IpcRequest {
            client_id: ClientId(client.into()),
            request_id: format!("{client}-1"),
            request: RpcRequest::DocumentOutline,
            reply,
        })
        .expect("queue outline request");
        app.drain_ipc_requests();
        let body = answer.try_recv().expect("outline response");
        JsonValue::parse(&body).expect("JSON outline response")
    }

    #[cfg(unix)]
    fn request_live_brokerage(
        app: &mut EditorApp,
        client: &str,
        request: editxr_core::command::RpcRequest,
    ) -> editxr_ipc::json::JsonValue {
        use editxr_document::ClientId;
        use editxr_ipc::{json::JsonValue, IpcRequest};
        use std::sync::mpsc;

        let (sink, inbox) = mpsc::sync_channel(1);
        app.attach_ipc(crate::ipc_host::IpcHost::new(None, inbox));
        let (reply, answer) = mpsc::sync_channel(1);
        sink.try_send(IpcRequest {
            client_id: ClientId(client.into()),
            request_id: format!("{client}-1"),
            request,
            reply,
        })
        .expect("queue brokerage request");
        app.drain_ipc_requests();
        let body = answer.try_recv().expect("brokerage response");
        JsonValue::parse(&body).expect("JSON brokerage response")
    }

    // mutant: M416R-app-broker-bypass - route block/neighborhood reads through the reducer instead of ContextBroker.
    // traceability: F-024-EVT-01 - live IPC host routes block and neighborhood reads through ContextBroker with descriptors.
    #[cfg(unix)]
    #[test]
    fn brokerage_block_and_neighborhood_dispatch_use_context_broker_at_ipc_host() {
        use editxr_core::command::RpcRequest;
        use editxr_ipc::json::JsonValue;

        let (mut app, _dir) = create_test_app("# First\nbody\n## Second\nmore\n");
        let block = request_live_brokerage(
            &mut app,
            "brokerage-block-client",
            RpcRequest::DocumentGetBlock {
                block_id: "blk_head_0".into(),
            },
        );
        assert!(block.get("error").is_none(), "{}", block.serialize());
        let block_descriptor = block.get("descriptor").expect("broker descriptor");
        assert_eq!(
            block.get("workspace_id").and_then(JsonValue::as_str),
            Some(app.editor_state.workspace_id().unwrap_or("default"))
        );
        assert_eq!(
            block.get("revision").and_then(JsonValue::as_u64),
            block_descriptor.get("revision").and_then(JsonValue::as_u64)
        );
        assert_eq!(
            block.get("block_id").and_then(JsonValue::as_str),
            Some("blk_head_0")
        );
        assert_eq!(
            block.get("kind").and_then(JsonValue::as_str),
            Some("heading")
        );
        assert!(block.get("content").and_then(JsonValue::as_str).is_some());
        assert!(
            app.editor_state.document_key.is_some(),
            "create_test_app must leave a live DocumentKey for anchor issuance"
        );
        let anchor = block
            .get("anchor_id")
            .and_then(JsonValue::as_str)
            .expect("live DocumentKey must mint a registered anchor_id");
        assert!(anchor.starts_with("__editxr.ipc."));
        assert!(
            app.editor_state
                .anchors
                .resolve(&editxr_document::AnchorId(anchor.to_owned()))
                .is_some(),
            "anchor must be registered at the block byte offset"
        );
        assert_eq!(
            block_descriptor
                .get("completeness")
                .and_then(JsonValue::as_str),
            Some("exact")
        );
        assert_eq!(
            block_descriptor.get("revision").and_then(JsonValue::as_u64),
            Some(0)
        );
        assert!(block_descriptor
            .get("block_ids")
            .and_then(JsonValue::as_array)
            .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some("blk_head_0"))));

        let neighborhood = request_live_brokerage(
            &mut app,
            "brokerage-neighborhood-client",
            RpcRequest::DocumentNeighborhood {
                block_id: "blk_head_0".into(),
                radius: 1,
                byte_budget: 128,
            },
        );
        assert!(
            neighborhood.get("error").is_none(),
            "{}",
            neighborhood.serialize()
        );
        let descriptor = neighborhood.get("descriptor").expect("broker descriptor");
        assert_eq!(
            descriptor.get("completeness").and_then(JsonValue::as_str),
            Some("bounded_neighborhood")
        );
        assert!(descriptor
            .get("block_ids")
            .and_then(JsonValue::as_array)
            .is_some_and(|ids| !ids.is_empty() && ids.len() <= 128));
        assert!(neighborhood.serialize().len() <= 65_536);
    }

    // mutant: X3 shift registered byte offset by +1 after insert_byte_offset
    // traceability: F-024-UBI-01 - brokerage block read registers IPC anchor at exact canonical byte offset.
    #[cfg(unix)]
    #[test]
    fn brokerage_block_registers_exact_byte_offset() {
        use editxr_core::command::RpcRequest;
        use editxr_document::{AnchorId, AnchorResolver, LogicalPosition};
        use editxr_ipc::json::JsonValue;

        // "## Second" is on source line 2, so its stable id is blk_head_2 (line, not index).
        let (mut app, _dir) = create_test_app("# First\nbody\n## Second\nmore\n");
        let block = request_live_brokerage(
            &mut app,
            "brokerage-offset-client",
            RpcRequest::DocumentGetBlock {
                block_id: "blk_head_2".into(),
            },
        );
        assert!(block.get("error").is_none(), "{}", block.serialize());
        let anchor = block
            .get("anchor_id")
            .and_then(JsonValue::as_str)
            .expect("anchor_id");
        let (_, expected_offset) = editxr_core::outline::block_json(
            app.editor_state.workspace_id().unwrap_or("default"),
            app.editor_state.document.revision().get(),
            app.editor_state.document.rope(),
            "blk_head_2",
            Some(anchor),
        )
        .expect("block offset");
        assert_eq!(
            app.editor_state
                .anchors
                .resolve(&AnchorId(anchor.to_owned())),
            Some(LogicalPosition::ByteOffset(expected_offset)),
            "registered offset must match the block's real byte offset"
        );
    }

    // mutant: X4 remove the 64-anchor FIFO bound in register_ipc_block_anchor
    // traceability: F-024-UBI-01 - brokerage block anchor registration evicts oldest entry at FIFO bound.
    #[cfg(unix)]
    #[test]
    fn brokerage_block_fifo_evicts_oldest_at_bound() {
        use editxr_core::command::RpcRequest;
        use editxr_core::MAX_IPC_HEADING_ANCHORS;
        use editxr_document::AnchorId;
        use editxr_ipc::json::JsonValue;
        use std::fmt::Write as _;

        // Each "# Hn" occupies three lines, so heading n lives on source line 3*n.
        let mut source = String::new();
        for index in 0..=MAX_IPC_HEADING_ANCHORS {
            writeln!(&mut source, "# H{index}\n\nbody {index}").unwrap();
        }
        let (mut app, _dir) = create_test_app(&source);
        let mut first_anchor = None;
        for index in 0..=MAX_IPC_HEADING_ANCHORS {
            let block_id = format!("blk_head_{}", index * 3);
            let block = request_live_brokerage(
                &mut app,
                &format!("fifo-client-{index}"),
                RpcRequest::DocumentGetBlock {
                    block_id: block_id.clone(),
                },
            );
            assert!(block.get("error").is_none(), "{}", block.serialize());
            let anchor = block
                .get("anchor_id")
                .and_then(JsonValue::as_str)
                .expect("anchor_id")
                .to_owned();
            if index == 0 {
                first_anchor = Some(anchor);
            }
        }
        assert_eq!(
            app.editor_state.ipc_anchor_ids.len(),
            MAX_IPC_HEADING_ANCHORS
        );
        let first = first_anchor.expect("first anchor");
        assert!(
            !app.editor_state
                .ipc_anchor_ids
                .contains(&AnchorId(first.clone())),
            "oldest IPC anchor must leave the FIFO after the bound fills"
        );
        assert!(
            app.editor_state
                .anchors
                .resolve(&AnchorId(first))
                .is_none(),
            "evicted IPC anchor must leave the store"
        );
    }

    // mutant: X7 remove the pending-selection-publication refusal in brokerage_block_body
    // traceability: F-024-UBI-02 - pending selection publication refuses brokerage block read without minting anchors.
    #[cfg(unix)]
    #[test]
    fn brokerage_block_refuses_pending_selection_publication_without_minting() {
        use editxr_core::command::{AppCommand, RpcRequest};
        use editxr_core::reduce;
        use editxr_core::state::SourceTarget;
        use editxr_document::{
            Affinity, Anchor, AnchorId, AnchorRef, ClientId, EditOp, LogicalPosition,
            MutationOrigin, SelectionMetadata, SelectionSnapshot, Transaction, TransactionId,
            TransactionMetadata,
        };
        use editxr_ipc::json::JsonValue;

        let (mut app, _dir) = create_test_app("intro\n# H\n");
        app.editor_state.anchors.insert_anchor(Anchor {
            id: AnchorId("edit".into()),
            affinity: Affinity::After,
            position: LogicalPosition::ByteOffset(0),
        });
        app.editor_state.installed_selection =
            SelectionMetadata::Present(SelectionSnapshot::caret_at(0, Affinity::After));
        app.editor_state.selection_revision = app.editor_state.document.revision();
        let target = SourceTarget {
            document_key: app
                .editor_state
                .document_key
                .expect("create_test_app opens a document"),
            path_key: app
                .editor_state
                .path_key
                .clone()
                .expect("create_test_app binds a path"),
        };
        let base_revision = app.editor_state.document.revision();
        let _effects = reduce(
            &mut app.editor_state,
            AppCommand::SemanticEdit {
                target,
                transaction: Transaction {
                    id: TransactionId("pending-probe".into()),
                    origin: MutationOrigin::Agent {
                        client_id: ClientId("probe".into()),
                    },
                    base_revision,
                    ops: vec![EditOp::InsertText {
                        at: AnchorRef {
                            anchor_id: AnchorId("edit".into()),
                            affinity: Affinity::After,
                        },
                        text: "P".into(),
                    }],
                    metadata: TransactionMetadata::default(),
                },
                anchors: Vec::new(),
            },
        );
        assert!(
            app.editor_state.selection_publication.is_some(),
            "semantic edit must leave a pending selection publication"
        );
        let ipc_before = app.editor_state.ipc_anchor_ids.clone();
        let anchors_before = app.editor_state.anchors.clone();
        let block = request_live_brokerage(
            &mut app,
            "pending-block-client",
            RpcRequest::DocumentGetBlock {
                block_id: "blk_head_1".into(),
            },
        );
        assert_eq!(
            block
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1005),
            "pending publication must refuse the live brokerage block read: {}",
            block.serialize()
        );
        assert_eq!(app.editor_state.ipc_anchor_ids, ipc_before);
        assert_eq!(app.editor_state.anchors, anchors_before);
        assert!(app.editor_state.selection_publication.is_some());
    }

    // mutant: M416-unknown-neighborhood-unwrap0 - map a missing centre to index 0
    // traceability: F-024-STA-01 - live IPC host returns rediscovery error for unknown neighborhood centre.
    #[cfg(unix)]
    #[test]
    fn brokerage_neighborhood_unknown_block_returns_rediscovery() {
        use editxr_core::command::RpcRequest;
        use editxr_ipc::json::JsonValue;

        let (mut app, _dir) = create_test_app("# A\n\n## B\n\n");
        let response = request_live_brokerage(
            &mut app,
            "unknown-neighborhood-client",
            RpcRequest::DocumentNeighborhood {
                block_id: "blk_head_nonexistent".into(),
                radius: 2,
                byte_budget: 65536,
            },
        );
        assert_eq!(
            response
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1004),
            "{}",
            response.serialize()
        );
        assert!(response
            .get("error")
            .and_then(|error| error.get("data"))
            .and_then(|data| data.get("suggested_rediscovery_path"))
            .and_then(JsonValue::as_str)
            .is_some_and(|path| path.contains("document_outline")));
        assert!(response.get("included_blocks").is_none());
        assert!(response.get("content").is_none());
    }

    #[cfg(unix)]
    fn outline_titles(response: &editxr_ipc::json::JsonValue) -> Vec<String> {
        use editxr_ipc::json::JsonValue;
        response
            .get("headings")
            .and_then(JsonValue::as_array)
            .unwrap_or_else(|| panic!("no headings in {}", response.serialize()))
            .iter()
            .filter_map(|heading| heading.get("title").and_then(JsonValue::as_str))
            .map(str::to_owned)
            .collect()
    }

    #[cfg(unix)]
    fn assert_untruncated(response: &editxr_ipc::json::JsonValue) {
        use editxr_ipc::json::JsonValue;
        let descriptor = response.get("descriptor").expect("ContextBroker descriptor");
        assert_eq!(
            descriptor.get("completeness").and_then(JsonValue::as_str),
            Some("outline_only")
        );
        assert_eq!(
            descriptor.get("is_truncated").and_then(JsonValue::as_bool),
            Some(false)
        );
    }

    // mutant: M416R-heading-refusal-restored - restore the 128-heading refusal and this outline gets 1006 instead of 129 headings.
    // traceability: F-024-EVT-01 - the live outline serves every heading main serves; the 128-block bound is changes_since's.
    #[cfg(unix)]
    #[test]
    fn brokerage_outline_host_serves_more_than_128_headings() {
        let source = brokerage_headings_source(129);
        let (mut app, _dir) = create_test_app(&source);
        let response = request_live_outline(&mut app, "brokerage-outline-129-client");
        assert!(response.get("error").is_none(), "{}", response.serialize());
        assert_eq!(outline_titles(&response).len(), 129);
        assert_untruncated(&response);
    }

    // mutant: M416R-document-refusal-restored - restore the 1 MiB or 65536-line outline refusal and these documents get 1006.
    // traceability: F-024-EVT-01 - documents over the changes_since document and line bounds keep their outline (main serves them).
    #[cfg(unix)]
    #[test]
    fn brokerage_outline_serves_documents_over_the_changes_since_size_and_line_bounds() {
        let body_line = "x".repeat(1023) + "\n";
        let large = format!("# First\n{}## Second\n{}# Third\n", body_line.repeat(750), body_line.repeat(750));
        assert!(large.len() > 1024 * 1024 + 400 * 1024, "{}", large.len());
        let (mut app, _dir) = create_test_app(&large);
        let response = request_live_outline(&mut app, "brokerage-outline-large-client");
        assert!(response.get("error").is_none(), "{}", response.serialize());
        assert_eq!(outline_titles(&response), ["First", "Second", "Third"]);
        assert_untruncated(&response);

        let many_lines = format!("# Top\n{}# Bottom\n", "\n".repeat(65_537));
        let (mut app, _dir) = create_test_app(&many_lines);
        let response = request_live_outline(&mut app, "brokerage-outline-lines-client");
        assert!(response.get("error").is_none(), "{}", response.serialize());
        assert_eq!(outline_titles(&response), ["Top", "Bottom"]);
        assert_untruncated(&response);
    }

    // mutant: M416R-truncation-not-marked - drop the truncated completeness/flag and this over-frame outline reads as complete.
    // traceability: F-024-UNW-01 - an outline beyond the response frame is truncated explicitly, never silently dropped.
    #[cfg(unix)]
    #[test]
    fn brokerage_outline_truncates_explicitly_at_the_response_frame() {
        use editxr_ipc::json::JsonValue;
        let source = brokerage_headings_source(20);
        let (mut app, _dir) = create_test_app(&source);
        let full = brokerage_outline_body_bounded(&mut app.editor_state, usize::MAX);
        let limit = full.len() - 1;
        let body = brokerage_outline_body_bounded(&mut app.editor_state, limit);
        assert!(body.len() <= limit, "{} > {limit}", body.len());
        let response = JsonValue::parse(&body).expect("JSON outline");
        let titles = outline_titles(&response);
        assert!(!titles.is_empty() && titles.len() < 20, "{titles:?}");
        let all = outline_titles(&JsonValue::parse(&full).expect("JSON full outline"));
        assert_eq!(titles, all[..titles.len()].to_vec(), "truncation keeps a source-order prefix");
        let descriptor = response.get("descriptor").expect("descriptor");
        assert_eq!(descriptor.get("completeness").and_then(JsonValue::as_str), Some("truncated"));
        assert_eq!(descriptor.get("is_truncated").and_then(JsonValue::as_bool), Some(true));
        let ids: Vec<&str> = descriptor
            .get("block_ids")
            .and_then(JsonValue::as_array)
            .expect("block ids")
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();
        let heading_ids: Vec<&str> = response
            .get("headings")
            .and_then(JsonValue::as_array)
            .expect("headings")
            .iter()
            .filter_map(|h| h.get("block_id").and_then(JsonValue::as_str))
            .collect();
        assert_eq!(ids, heading_ids, "descriptor block IDs describe exactly the returned headings");
        let measure: usize = titles.iter().map(|t| t.len() + 8).sum();
        assert_eq!(descriptor.get("total_bytes").and_then(JsonValue::as_u64), Some(measure as u64));
        // Stable: a frame of exactly the truncated body's size returns that same body.
        assert_eq!(brokerage_outline_body_bounded(&mut app.editor_state, body.len()), body);
        // At exactly the full size nothing is cut.
        assert_eq!(brokerage_outline_body_bounded(&mut app.editor_state, full.len()), full);
    }

    // mutant: M416R-frame-refusal-dropped - return an over-frame body when even an empty outline cannot fit.
    // traceability: F-024-UNW-01 - a frame too small for any outline is an explicit resource refusal.
    #[cfg(unix)]
    #[test]
    fn brokerage_outline_refuses_when_no_outline_fits_the_frame() {
        use editxr_ipc::json::JsonValue;
        let source = brokerage_headings_source(3);
        let (mut app, _dir) = create_test_app(&source);
        let revision = app.editor_state.document.revision();
        let body = brokerage_outline_body_bounded(&mut app.editor_state, 16);
        let response = JsonValue::parse(&body).expect("JSON refusal");
        assert_eq!(
            response.get("error").and_then(|e| e.get("code")).and_then(JsonValue::as_i64),
            Some(1006)
        );
        assert!(response.get("headings").is_none());
        assert_eq!(app.editor_state.document.revision(), revision);
    }

    // mutant: M416-changed-blocks-omitted - omit the host's changed-block result and this live IPC response assertion fails.
    // traceability: F-024-EVT-02 - the UI IPC host runs ContextBroker against live state and returns its revision descriptor.
    #[cfg(unix)]
    #[allow(clippy::too_many_lines)] // Keep the response and rejection cases in one mapped IPC-host scenario.
    #[test]
    fn brokerage_changes_since_uses_context_broker_at_ipc_host() {
        use editxr_core::command::RpcRequest;
        use editxr_document::{BufferRevision, ClientId};
        use editxr_ipc::{json::JsonValue, IpcRequest};
        use std::sync::mpsc;

        let (mut app, _dir) = create_test_app("# First\nfirst body\n# Second\nsecond body\n");
        app.cursor_row = 2;
        app.cursor_col = 2;
        app.handle_key("x");
        let current_revision = app.editor_state.document.revision();
        assert_eq!(
            current_revision.get(),
            1,
            "precondition: one committed edit"
        );

        let (sink, inbox) = mpsc::sync_channel(1);
        app.attach_ipc(crate::ipc_host::IpcHost::new(None, inbox));
        let (reply, answer) = mpsc::sync_channel(1);
        sink.try_send(IpcRequest {
            client_id: ClientId("brokerage-test-client".into()),
            request_id: "changes-1".into(),
            request: RpcRequest::DocumentChangesSince {
                since_revision: BufferRevision::INITIAL,
            },
            reply,
        })
        .expect("queue brokerage request");

        app.drain_ipc_requests();
        let body = answer.try_recv().expect("brokerage response");
        let response = JsonValue::parse(&body).expect("JSON brokerage response");
        assert_eq!(
            response.get("base_revision").and_then(JsonValue::as_u64),
            Some(0)
        );
        assert_eq!(
            response.get("current_revision").and_then(JsonValue::as_u64),
            Some(current_revision.get())
        );
        assert_eq!(
            response
                .get("changed_blocks")
                .and_then(JsonValue::as_array)
                .map(|values| values
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<_>>()),
            Some(vec!["blk_head_2"])
        );
        assert_eq!(
            response
                .get("invalidated_blocks")
                .and_then(JsonValue::as_array),
            Some([].as_slice()),
            "the current slice has no persisted invalidation index"
        );
        assert_eq!(
            response.get("summary").and_then(JsonValue::as_str),
            Some("Changes between revision 0 and 1: 1 changed blocks, 0 invalidated blocks")
        );
        assert_eq!(
            response
                .get("descriptor")
                .and_then(|descriptor| descriptor.get("revision"))
                .and_then(JsonValue::as_u64),
            Some(current_revision.get())
        );
        assert_eq!(
            response
                .get("descriptor")
                .and_then(|descriptor| descriptor.get("workspace"))
                .and_then(JsonValue::as_str),
            Some(app.editor_state.workspace_id().unwrap_or("default"))
        );
        assert_eq!(
            response
                .get("descriptor")
                .and_then(|descriptor| descriptor.get("block_ids"))
                .and_then(JsonValue::as_array)
                .map(|values| values
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<_>>()),
            Some(vec!["blk_head_2"])
        );
        assert_eq!(
            response
                .get("descriptor")
                .and_then(|descriptor| descriptor.get("completeness"))
                .and_then(JsonValue::as_str),
            Some("exact")
        );
        assert_eq!(
            response
                .get("descriptor")
                .and_then(|descriptor| descriptor.get("is_truncated"))
                .and_then(JsonValue::as_bool),
            Some(false)
        );

        let same_revision = JsonValue::parse(&brokerage_changes_since_body(
            &mut app.editor_state,
            current_revision,
        ))
        .expect("same-revision response");
        assert_eq!(
            same_revision
                .get("base_revision")
                .and_then(JsonValue::as_u64),
            Some(current_revision.get())
        );
        assert_eq!(
            same_revision
                .get("changed_blocks")
                .and_then(JsonValue::as_array),
            Some([].as_slice()),
            "since=current must produce an empty change set"
        );
        assert_eq!(
            same_revision
                .get("descriptor")
                .and_then(|descriptor| descriptor.get("block_ids"))
                .and_then(JsonValue::as_array),
            Some([].as_slice())
        );

        let future = JsonValue::parse(&brokerage_changes_since_body(
            &mut app.editor_state,
            BufferRevision::from_u64(99),
        ))
        .expect("future revision error body");
        let error = future.get("error").expect("error member");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(-32602));
        assert!(
            future.get("id").is_none(),
            "body is not a nested JSON-RPC envelope"
        );
        assert!(future.get("jsonrpc").is_none());

        app.editor_state.degradation.large_file_mode = true;
        let denied_large_mode = JsonValue::parse(&brokerage_changes_since_body(
            &mut app.editor_state,
            BufferRevision::INITIAL,
        ))
        .expect("large-file error body");
        assert_eq!(
            denied_large_mode
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1006)
        );
        app.editor_state.degradation.large_file_mode = false;
        assert!(brokerage_request_within_limits(
            false,
            MAX_BROKERAGE_DOCUMENT_BYTES,
            0,
            MAX_BROKERAGE_REVISIONS,
        )
        .is_ok());
        assert_eq!(
            brokerage_request_within_limits(false, MAX_BROKERAGE_DOCUMENT_BYTES + 1, 0, 0,)
                .expect_err("one byte over the source bound")
                .code
                .code(),
            1006
        );
        assert_eq!(
            brokerage_request_within_limits(false, 0, 0, MAX_BROKERAGE_REVISIONS + 1)
                .expect_err("one revision over the window")
                .code
                .code(),
            1006
        );
        assert!(brokerage_block_count_within_limit(MAX_BROKERAGE_BLOCKS, "changes_since").is_ok());
        assert_eq!(
            brokerage_block_count_within_limit(MAX_BROKERAGE_BLOCKS + 1, "changes_since")
                .expect_err("one heading over the response bound")
                .code
                .code(),
            1006
        );
        let headings_128 = brokerage_headings_source(MAX_BROKERAGE_BLOCKS);
        let exact_heading_source =
            editxr_document::DocumentRope::from_bytes(headings_128.as_bytes())
                .expect("valid bounded outline source");
        assert!(brokerage_outline_within_limits(&exact_heading_source, "changes_since").is_ok());
        let headings_129 = brokerage_headings_source(MAX_BROKERAGE_BLOCKS + 1);
        let over_heading_source =
            editxr_document::DocumentRope::from_bytes(headings_129.as_bytes())
                .expect("valid over-bound outline source");
        assert_eq!(
            brokerage_outline_within_limits(&over_heading_source, "changes_since")
                .expect_err("outline must be bounded before extraction")
                .code
                .code(),
            1006
        );
        let at_line_limit = editxr_document::DocumentRope::from_bytes(
            vec![b'\n'; MAX_BROKERAGE_LINES - 1].as_slice(),
        )
        .expect("valid bounded line source");
        assert!(brokerage_outline_within_limits(&at_line_limit, "changes_since").is_ok());
        let over_line_limit =
            editxr_document::DocumentRope::from_bytes(vec![b'\n'; MAX_BROKERAGE_LINES].as_slice())
                .expect("valid over-bound line source");
        assert_eq!(
            brokerage_outline_within_limits(&over_line_limit, "changes_since")
                .expect_err("line scan must be bounded")
                .code
                .code(),
            1006
        );
        assert!(brokerage_edit_count_within_limit(MAX_BROKERAGE_EDITS).is_ok());
        assert_eq!(
            brokerage_edit_count_within_limit(MAX_BROKERAGE_EDITS + 1)
                .expect_err("one edit over the work bound")
                .code
                .code(),
            1006
        );
        let (mut bounded_app, _bounded_dir) = create_test_app(&headings_128);
        bounded_app.cursor_col = 2;
        bounded_app.handle_key("x");
        let exactly_128 = JsonValue::parse(&brokerage_changes_since_body(
            &mut bounded_app.editor_state,
            BufferRevision::INITIAL,
        ))
        .expect("response at heading bound");
        assert!(exactly_128.get("error").is_none());

        let (mut over_bound_app, _over_bound_dir) = create_test_app(&headings_129);
        over_bound_app.cursor_col = 2;
        over_bound_app.handle_key("x");
        let over_128 = JsonValue::parse(&brokerage_changes_since_body(
            &mut over_bound_app.editor_state,
            BufferRevision::INITIAL,
        ))
        .expect("response above heading bound");
        assert_eq!(
            over_128
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_i64),
            Some(1006)
        );
    }

    #[cfg(unix)]
    // mutant: M416-future-revision-accepted - remove the future-revision guard and the exact safe maximum no longer returns invalid-params.
    // traceability: F-024-EVT-02 - the exact safe integer is rejected by host validation as a future revision.
    #[test]
    fn brokerage_changes_since_exact_safe_integer_gets_future_revision_error() {
        let (mut app, _dir) = create_test_app("body\n");
        let response =
            request_brokerage_changes(&mut app, BufferRevision::from_u64(9_007_199_254_740_991));
        assert_eq!(
            response
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32602),
            "future safe integer is an invalid-params error"
        );
        assert_eq!(
            response
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(JsonValue::as_str),
            Some("since_revision is newer than the current document revision"),
            "the exact JSON-safe maximum passed request parsing and reached host validation"
        );
        let over_limit = request_brokerage_changes(
            &mut app,
            BufferRevision::from_u64(9_007_199_254_740_991 + 1),
        );
        assert_eq!(
            over_limit
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_i64),
            Some(-32602),
            "host validates revision ordering before parser-specific safe-integer constraints"
        );
        assert_eq!(
            over_limit
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(JsonValue::as_str),
            Some("since_revision is newer than the current document revision"),
            "the host independently rejects max+1 when called below the listener parser"
        );
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-changed-blocks-omitted - omitting projected changed blocks makes the returned contiguous-range result fail.
    // traceability: F-024-EVT-02 - edit ranges are remapped across contiguous revisions.
    fn brokerage_changes_since_projects_ranges_across_contiguous_revisions() {
        let (mut app, _dir) = create_test_app("# A\na\n# B\nb\n");
        commit_brokerage_insert(&mut app, 8, "x", "edit-heading-b");
        commit_brokerage_insert(&mut app, 4, "123456789", "grow-heading-a-body");

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        assert_eq!(
            response
                .get("changed_blocks")
                .and_then(JsonValue::as_array)
                .map(|blocks| blocks
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<_>>()),
            Some(vec!["blk_head_0", "blk_head_2"]),
            "the second edit changes A and the remapped first edit still changes B"
        );
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-changed-blocks-omitted - dropping changed-block projection breaks the multi-edit response assertion.
    // traceability: F-024-EVT-02 - multi-edit transactions remap prior edits and replay inverse edits in reverse.
    fn brokerage_changes_since_maps_multi_edit_transactions_and_inverse_replay() {
        let (mut app, _dir) = create_test_app("intro\n# A\na\n# B\nb\n# C\nc\n");
        // First revision changes C. The second revision inserts before all blocks,
        // then edits B in the same transaction. The old C edit must be remapped
        // through the whole transaction, and inverse replay must undo its edits
        // from right to left to recover the original outline.
        commit_brokerage_insert(&mut app, 21, "x", "multi-edit-prior-C");
        commit_brokerage_multi_insert(
            &mut app,
            &[(0, "WXYZ"), (14, "Y")],
            "multi-edit-prefix-and-B",
        );

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        assert_eq!(
            response
                .get("changed_blocks")
                .and_then(JsonValue::as_array)
                .map(|blocks| blocks.iter().filter_map(JsonValue::as_str).collect::<Vec<_>>()),
            Some(vec!["blk_head_3", "blk_head_5", "blk_line_0"]),
            "the prior C range and both edits in the current transaction are mapped to their blocks"
        );
        assert!(response.get("error").is_none());
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-malformed-edit-order-accepted - remove the ordering refusal and this fixture reaches the accepted result.
    // traceability: F-024-EVT-02 - malformed edit ordering and offset overflow are rejected safely.
    fn brokerage_offset_mapping_rejects_malformed_edits_without_panicking() {
        use editxr_document::SourceEdit;

        let unordered = [
            SourceEdit {
                byte_range: 10..15,
                removed: "abcde".into(),
                inserted: String::new(),
            },
            SourceEdit {
                byte_range: 2..2,
                removed: String::new(),
                inserted: "x".into(),
            },
        ];
        assert_eq!(map_change_offset(0, false, &unordered), None);
        assert_eq!(map_change_range((0, 1), &unordered), None);

        let invalid_start = 3;
        let invalid_end = 2;
        let invalid_range = [SourceEdit {
            byte_range: invalid_start..invalid_end,
            removed: String::new(),
            inserted: String::new(),
        }];
        assert_eq!(map_change_offset(0, false, &invalid_range), None);

        let overflowing = [SourceEdit {
            byte_range: usize::MAX..usize::MAX,
            removed: String::new(),
            inserted: "x".into(),
        }];
        assert_eq!(map_change_offset(usize::MAX, true, &overflowing), None);
    }

    #[cfg(unix)]
    // mutant: M416-cumulative-edit-limit-not-accumulated - use only the current revision's edit count.
    // mutant: M416-cumulative-edit-limit-exclusive - reject exactly 128 accumulated edits.
    #[test]
    // traceability: F-024-EVT-02 - the 128 edit-work bound accumulates across revisions.
    fn brokerage_changes_since_enforces_edit_limit_across_revisions() {
        let source = format!("{}\n# H\n", "a".repeat(300));
        let (mut accepted_app, _accepted_dir) = create_test_app(&source);
        commit_brokerage_insert_batch(&mut accepted_app, 0, 64, "accepted-first-revision");
        assert_eq!(accepted_app.editor_state.document.revision().get(), 1);
        commit_brokerage_insert_batch(&mut accepted_app, 130, 64, "accepted-second-revision");
        assert_eq!(accepted_app.editor_state.document.revision().get(), 2);

        let accepted = request_brokerage_changes(&mut accepted_app, BufferRevision::INITIAL);
        assert_eq!(
            accepted.get("base_revision").and_then(JsonValue::as_u64),
            Some(0)
        );
        assert_eq!(
            accepted.get("current_revision").and_then(JsonValue::as_u64),
            Some(2)
        );
        assert!(accepted.get("error").is_none(), "exactly 128 edits are accepted");
        assert_eq!(
            accepted
                .get("changed_blocks")
                .and_then(JsonValue::as_array)
                .map(|blocks| blocks.iter().filter_map(JsonValue::as_str).collect::<Vec<_>>()),
            Some(vec!["blk_line_0"])
        );

        let (mut app, _dir) = create_test_app(&source);
        commit_brokerage_insert_batch(&mut app, 0, 64, "first-revision");
        assert_eq!(app.editor_state.document.revision().get(), 1);
        commit_brokerage_insert_batch(&mut app, 130, 65, "second-revision");
        assert_eq!(app.editor_state.document.revision().get(), 2);

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        let error = response
            .get("error")
            .expect("edit work across revisions is bounded");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1006));
        assert!(error
            .get("message")
            .and_then(JsonValue::as_str)
            .is_some_and(|message| message.contains("128-edit")));
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-changed-blocks-omitted - dropping preamble/heading projection loses one of the expected IDs.
    // traceability: F-024-EVT-02 - a range crossing a heading reports both preamble and heading blocks.
    fn brokerage_changes_since_reports_preamble_when_range_crosses_heading() {
        let (mut app, _dir) = create_test_app("intro\n# A\nbody\n");
        // Replace bytes 2..10 ("tro\\n# A\\n") without changing line count or heading IDs.
        commit_brokerage_replace(&mut app, 2, 10, "trox\n# A\n", "preamble-cross-heading");

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        assert_eq!(
            response
                .get("changed_blocks")
                .and_then(JsonValue::as_array)
                .map(|blocks| blocks
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<_>>()),
            Some(vec!["blk_head_1", "blk_line_0"]),
            "the changed preamble bytes remain visible alongside the overlapping heading"
        );
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-changed-blocks-omitted - omitting changed-line projection loses the expected source-line IDs.
    // traceability: F-024-EVT-02 - a multiline preamble edit reports every touched source-line block.
    fn brokerage_changes_since_reports_each_touched_preamble_line() {
        let (mut app, _dir) = create_test_app("alpha\nbeta\ngamma\n# H\n");
        commit_brokerage_replace(
            &mut app,
            0,
            17,
            "ALPHA\nBETA\nGAMMA\n",
            "multiline-preamble",
        );

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        assert_eq!(
            response
                .get("changed_blocks")
                .and_then(JsonValue::as_array)
                .map(|blocks| blocks
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<_>>()),
            Some(vec!["blk_line_0", "blk_line_1", "blk_line_2"]),
            "the replaced bytes cover each affected preamble line"
        );
    }

    #[cfg(unix)]
    // mutant: M416-preamble-full-scan - count all document rows per range; the asserted 19-units-per-edit bound must fail.
    // mutant: M416-duplicate-preamble-lookup - repeat the binary search for each candidate line and the aggregate work bound fails.
    // traceability: F-024-EVT-02 - 128 sparse edits over 65k rows use work proportional to edits.
    #[test]
    fn brokerage_changes_since_bounds_work_for_sparse_edits_in_a_large_preamble() {
        use editxr_document::{AnchorRange, EditOp};

        // A trailing newline contributes the final empty rope row, so 65,535
        // source rows exercise the exact 65,536-row host boundary.
        let rows = 65_535usize;
        let source = "x\n".repeat(rows);
        let (mut app, _dir) = create_test_app(&source);
        let edits = (0..MAX_BROKERAGE_EDITS)
            .map(|row| {
                let start = AnchorId(format!("large-preamble-{row}-start"));
                let end = AnchorId(format!("large-preamble-{row}-end"));
                app.editor_state
                    .anchors
                    .insert_byte_offset(&start.0, row * 2);
                app.editor_state
                    .anchors
                    .insert_byte_offset(&end.0, row * 2 + 1);
                EditOp::ReplaceRange {
                    range: AnchorRange {
                        start: AnchorRef {
                            anchor_id: start,
                            affinity: Affinity::Before,
                        },
                        end: AnchorRef {
                            anchor_id: end,
                            affinity: Affinity::After,
                        },
                    },
                    text: "y".into(),
                }
            })
            .collect();
        let transaction = Transaction {
            id: TransactionId("sparse-large-preamble".into()),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops: edits,
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("128 line-preserving sparse replacements commit");

        assert_eq!(
            app.editor_state.document.rope().len_lines(),
            MAX_BROKERAGE_LINES
        );
        let host_response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        assert!(
            host_response.get("error").is_none(),
            "the sparse fixture is admitted through the live host: {host_response:?}"
        );
        assert_eq!(
            host_response
                .get("changed_blocks")
                .and_then(JsonValue::as_array)
                .map(<[JsonValue]>::len),
            Some(MAX_BROKERAGE_BLOCKS),
            "the live host returns the changed preamble rows"
        );
        let rope = app.editor_state.document.rope();
        let ranges = brokerage_collect_changed_ranges(
            &app.editor_state,
            BufferRevision::INITIAL,
            app.editor_state.document.revision(),
        )
        .expect("retained edits fit the brokerage work limit");
        assert_eq!(ranges.len(), MAX_BROKERAGE_EDITS);
        assert!(
            ranges.iter().all(|range| range.start < range.end),
            "one-byte replacements must exercise the non-empty-range lookup path"
        );
        let mut changed = std::collections::BTreeSet::new();
        let work =
            brokerage_project_preamble_ranges(rope, rope.len_bytes() + 1, &ranges, &mut changed)
                .expect("projection work remains bounded independently of document line count");
        assert_eq!(changed.len(), MAX_BROKERAGE_BLOCKS);
        let max_search_steps = (usize::BITS - rope.len_lines().leading_zeros()) as usize;
        assert_eq!(
            max_search_steps, 17,
            "65,536 rows need at most 17 binary probes"
        );
        assert!(
            work <= MAX_BROKERAGE_EDITS * (2 + max_search_steps),
            "work {work} exceeds the logarithmic lookup bound for 65,536 rows"
        );
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-revision-gap-accepted - accept a non-contiguous retained history and the stale-revision error assertion fails.
    // traceability: F-024-EVT-02 - a later edit cannot hide a gap after undo.
    fn brokerage_changes_since_rejects_a_gap_followed_by_a_new_edit() {
        let (mut app, _dir) = create_test_app("# A\na\n");
        commit_brokerage_insert(&mut app, 4, "x", "gap-then-undo");
        app.editor_state
            .document
            .undo(&mut app.editor_state.anchors)
            .expect("undo advances the revision");
        commit_brokerage_insert(&mut app, 4, "y", "new-branch-after-undo");

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        let error = response
            .get("error")
            .expect("the later applied entry must not hide the missing revision");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1001));
        assert!(error
            .get("message")
            .and_then(JsonValue::as_str)
            .is_some_and(|message| message.contains("stale")));
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-outline-heading-limit-bypassed - remove the base-heading bound and this test's over-limit case is accepted.
    // traceability: F-024-EVT-02 - base outline reconstruction obeys the host heading cap.
    fn brokerage_outline_ids_refuse_more_than_the_host_heading_bound() {
        let at_limit = brokerage_headings_source(MAX_BROKERAGE_BLOCKS);
        let at_limit = editxr_document::DocumentRope::from_bytes(at_limit.as_bytes())
            .expect("bounded heading source is valid UTF-8");
        assert_eq!(
            brokerage_outline_ids(&at_limit).map(|ids| ids.len()),
            Some(MAX_BROKERAGE_BLOCKS)
        );

        let above_limit = brokerage_headings_source(MAX_BROKERAGE_BLOCKS + 1);
        let above_limit = editxr_document::DocumentRope::from_bytes(above_limit.as_bytes())
            .expect("over-limit heading source is valid UTF-8");
        assert_eq!(brokerage_outline_ids(&above_limit), None);
    }

    #[cfg(unix)]
    // mutant: M416-line-shift-not-refused - omit per-edit newline-count validation and this stale base is accepted.
    // traceability: F-024-EVT-02 - net-zero line-count edits still invalidate row IDs.
    #[test]
    fn brokerage_changes_since_refuses_when_preamble_line_ids_are_reindexed_even_if_line_count_recovers(
    ) {
        let source = "alpha\nbeta\n# H\n";
        let (mut app, _dir) = create_test_app(source);
        let original_lines = app.editor_state.document.rope().len_lines();

        // Insert a leading row, then remove the alpha/beta separator. The final
        // line count and heading ID are unchanged, while blk_line_0/1 now name
        // different source rows than they did at the requested revision.
        commit_brokerage_insert(&mut app, 0, "\n", "reindex-leading-row");
        commit_brokerage_replace(&mut app, 6, 7, "", "reindex-remove-separator");
        assert_eq!(app.editor_state.document.rope().len_lines(), original_lines);

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        let error = response
            .get("error")
            .expect("reindexed preamble row IDs require a fresh outline");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1001));
        assert!(error
            .get("message")
            .and_then(JsonValue::as_str)
            .is_some_and(|message| message.contains("block IDs may have changed")));
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-non-lf-row-break-accepted - ignore CR/Unicode separators and these count-preserving moves return stale row IDs.
    // traceability: F-024-EVT-02 - edits that alter any source row separator require a fresh outline.
    fn brokerage_changes_since_refuses_non_lf_row_separator_edits() {
        for (separator, label) in [("\r", "CR"), ("\u{2028}", "LINE SEPARATOR")] {
            let source = format!("a{separator}bc\n# H\n");
            let (mut app, _dir) = create_test_app(&source);
            let before_lines = app.editor_state.document.rope().len_lines();
            let before_ids = brokerage_outline_ids(app.editor_state.document.rope())
                .expect("small outline is bounded");
            let start = AnchorId(format!("non-lf-{label}-start"));
            let end = AnchorId(format!("non-lf-{label}-end"));
            let destination = AnchorId(format!("non-lf-{label}-destination"));
            app.editor_state.anchors.insert_byte_offset(&start.0, 1);
            app.editor_state
                .anchors
                .insert_byte_offset(&end.0, 1 + separator.len());
            app.editor_state
                .anchors
                .insert_byte_offset(&destination.0, 3 + separator.len());
            let transaction = Transaction {
                id: TransactionId(format!("move-non-lf-{label}")),
                origin: MutationOrigin::HumanInput,
                base_revision: app.editor_state.document.revision(),
                ops: vec![
                    EditOp::DeleteRange {
                        range: AnchorRange {
                            start: AnchorRef {
                                anchor_id: start,
                                affinity: Affinity::Before,
                            },
                            end: AnchorRef {
                                anchor_id: end,
                                affinity: Affinity::After,
                            },
                        },
                    },
                    EditOp::InsertText {
                        at: AnchorRef {
                            anchor_id: destination,
                            affinity: Affinity::After,
                        },
                        text: separator.into(),
                    },
                ],
                metadata: TransactionMetadata::default(),
            };
            app.editor_state
                .document
                .commit(&transaction, &mut app.editor_state.anchors)
                .expect("separator relocation commits");
            assert_eq!(app.editor_state.document.rope().len_lines(), before_lines);
            assert_eq!(
                brokerage_outline_ids(app.editor_state.document.rope()),
                Some(before_ids)
            );

            let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
            let error = response
                .get("error")
                .unwrap_or_else(|| panic!("moving {label} must invalidate source-row IDs"));
            assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1001));
            assert!(error
                .get("message")
                .and_then(JsonValue::as_str)
                .is_some_and(|message| message.contains("block IDs may have changed")));
        }
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-oversized-transaction-remapped-first - validate ordering before the edit-count cap and this invalid 129-edit transaction returns stale instead of resource-limit.
    // mutant: M416-byte-cap-after-order - validate ordering before byte accounting and an oversized unordered edit returns stale instead of resource-limit.
    // mutant: M416-edit-byte-budget-not-cumulative - ignore prior revisions' byte accounting and the over-limit continuation is accepted.
    // traceability: F-024-EVT-02 - cumulative transaction edits and bytes are rejected before ordering or remapping.
    fn brokerage_revision_edit_limits_precede_order_validation() {
        let one_edit = editxr_document::SourceEdit {
            byte_range: 0..0,
            removed: String::new(),
            inserted: String::new(),
        };
        assert_eq!(
            brokerage_revision_edits_within_limits(MAX_BROKERAGE_EDITS - 1, 0, &[one_edit])
                .expect("the last edit at the limit is admitted"),
            (MAX_BROKERAGE_EDITS, 0)
        );

        let oversized_unordered = (0..=MAX_BROKERAGE_EDITS)
            .map(|index| editxr_document::SourceEdit {
                byte_range: if index == 0 { 1..2 } else { 0..1 },
                removed: String::new(),
                inserted: String::new(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            brokerage_revision_edits_within_limits(0, 0, &oversized_unordered)
                .expect_err("edit count is rejected before ordering/remap work")
                .code
                .code(),
            1006
        );
        let just_over_byte_limit = editxr_document::SourceEdit {
            byte_range: 0..0,
            removed: String::new(),
            inserted: "x".into(),
        };
        assert_eq!(
            brokerage_revision_edits_within_limits(
                0,
                MAX_BROKERAGE_EDIT_BYTES,
                std::slice::from_ref(&just_over_byte_limit)
            )
            .expect_err("edit bytes are accumulated across revisions")
            .code
            .code(),
            1006
        );
        assert_eq!(
            brokerage_revision_edits_within_limits(
                0,
                MAX_BROKERAGE_EDIT_BYTES - 1,
                std::slice::from_ref(&just_over_byte_limit)
            )
            .expect("the exact cumulative byte limit is admitted"),
            (1, MAX_BROKERAGE_EDIT_BYTES)
        );
        assert_eq!(
            brokerage_revision_edits_within_limits(
                0,
                MAX_BROKERAGE_EDIT_BYTES - 2,
                std::slice::from_ref(&just_over_byte_limit)
            )
            .expect("one byte below the cumulative limit is admitted"),
            (1, MAX_BROKERAGE_EDIT_BYTES - 1)
        );

        let oversized_unordered_payload = vec![
            editxr_document::SourceEdit {
                byte_range: 1..2,
                removed: String::new(),
                inserted: "x".repeat(MAX_BROKERAGE_EDIT_BYTES),
            },
            editxr_document::SourceEdit {
                byte_range: 0..1,
                removed: String::new(),
                inserted: "y".into(),
            },
        ];
        assert_eq!(
            brokerage_revision_edits_within_limits(0, 0, &oversized_unordered_payload)
                .expect_err("oversized byte payload is rejected before order validation")
                .code
                .code(),
            1006
        );
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-collect-remaps-before-cumulative-limits - move retained-range mapping before brokerage_revision_edits_within_limits and these oversized unordered revisions return stale instead of resource-limit.
    // traceability: F-024-EVT-02 - the production revision append boundary enforces cumulative caps before remapping earlier changed ranges.
    fn brokerage_revision_limits_precede_remapping_prior_ranges() {
        let prior_range = BrokerageChangedRange {
            start: 1,
            end: 2,
            include_end_row: false,
        };
        let mut count_ranges = vec![prior_range];
        let (mut count, mut bytes) = (0, 0);
        let count_over_unordered = (0..=MAX_BROKERAGE_EDITS)
            .map(|index| editxr_document::SourceEdit {
                byte_range: if index == 0 { 1..2 } else { 0..1 },
                removed: String::new(),
                inserted: String::new(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            brokerage_append_revision_ranges(
                &mut count_ranges,
                &mut count,
                &mut bytes,
                &count_over_unordered,
            )
            .expect_err("count cap precedes remapping the prior range")
            .code
            .code(),
            1006
        );

        let mut byte_ranges = vec![prior_range];
        let (mut count, mut bytes) = (0, 0);
        let byte_over_unordered = vec![
            editxr_document::SourceEdit {
                byte_range: 1..2,
                removed: String::new(),
                inserted: "x".repeat(MAX_BROKERAGE_EDIT_BYTES),
            },
            editxr_document::SourceEdit {
                byte_range: 0..1,
                removed: String::new(),
                inserted: "y".into(),
            },
        ];
        assert_eq!(
            brokerage_append_revision_ranges(
                &mut byte_ranges,
                &mut count,
                &mut bytes,
                &byte_over_unordered,
            )
            .expect_err("byte cap precedes remapping the prior range")
            .code
            .code(),
            1006
        );
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-cumulative-count-current-revision-only - use edits.len() instead of cumulative_edits + edits.len() and this ordered 65-edit revision is incorrectly accepted.
    // traceability: F-024-EVT-02 - the edit work budget accumulates across revisions before any range is appended.
    fn brokerage_changes_since_preflights_cumulative_count_before_mapping() {
        let mut changed_ranges = Vec::new();
        let (mut cumulative_edits, mut cumulative_bytes) = (MAX_BROKERAGE_EDITS - 64, 0);
        let ordered_edits = (0..65)
            .map(|index| editxr_document::SourceEdit {
                byte_range: index..index,
                removed: String::new(),
                inserted: String::new(),
            })
            .collect::<Vec<_>>();

        let error = brokerage_append_revision_ranges(
            &mut changed_ranges,
            &mut cumulative_edits,
            &mut cumulative_bytes,
            &ordered_edits,
        )
        .expect_err("64 prior edits plus 65 ordered edits exceed the cumulative limit");
        assert_eq!(error.code.code(), 1006);
        assert!(error.message.contains("128-edit"));
        assert!(changed_ranges.is_empty(), "refused work is never appended");
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-crlf-boundary-change-accepted - skip whole-revision separator signatures and these boundary edits retain stale row IDs.
    // traceability: F-024-EVT-02 - edits that split or merge CRLF boundaries require fresh row identities.
    fn brokerage_changes_since_refuses_crlf_boundary_split_and_merge() {
        let (mut split, _split_dir) = create_test_app("intro\r\n# H\r\n");
        // Insert ordinary text between CR and LF: the edit payload contains no separator,
        // but the document changes from CRLF to CR + LF at that boundary.
        commit_brokerage_insert(&mut split, 6, "x", "split-crlf-boundary");
        let split_response = request_brokerage_changes(&mut split, BufferRevision::INITIAL);
        let split_error = split_response
            .get("error")
            .expect("splitting CRLF requires fresh line identities");
        assert_eq!(
            split_error.get("code").and_then(JsonValue::as_i64),
            Some(1001)
        );

        let (mut merge, _merge_dir) = create_test_app("intro\rx\n# H\n");
        commit_brokerage_replace(&mut merge, 6, 7, "", "merge-crlf-boundary");
        let merge_response = request_brokerage_changes(&mut merge, BufferRevision::INITIAL);
        let merge_error = merge_response
            .get("error")
            .expect("merging CRLF requires fresh line identities");
        assert_eq!(
            merge_error.get("code").and_then(JsonValue::as_i64),
            Some(1001)
        );
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-line-break-relocation-undetected - skip the per-edit separator comparison and this same-count newline move returns stale preamble IDs as current.
    // traceability: F-024-EVT-02 - moving a row separator changes source-line identities even when document separator totals are unchanged.
    fn brokerage_changes_since_refuses_line_break_relocation_with_same_counts() {
        let (mut app, _dir) = create_test_app("a\nbc\n# H\n");
        let delete_start = AnchorId("relocate-break-delete-start".into());
        let delete_end = AnchorId("relocate-break-delete-end".into());
        let insert_at = AnchorId("relocate-break-insert-at".into());
        app.editor_state
            .anchors
            .insert_byte_offset(&delete_start.0, 1);
        app.editor_state
            .anchors
            .insert_byte_offset(&delete_end.0, 2);
        app.editor_state.anchors.insert_byte_offset(&insert_at.0, 3);
        let transaction = Transaction {
            id: TransactionId("relocate-line-break-with-same-counts".into()),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops: vec![
                EditOp::DeleteRange {
                    range: AnchorRange {
                        start: AnchorRef {
                            anchor_id: delete_start,
                            affinity: Affinity::Before,
                        },
                        end: AnchorRef {
                            anchor_id: delete_end,
                            affinity: Affinity::After,
                        },
                    },
                },
                EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id: insert_at,
                        affinity: Affinity::After,
                    },
                    text: "\n".into(),
                },
            ],
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("line separator relocation commits as one revision");

        assert_eq!(app.editor_state.document.rope().len_lines(), 4);
        assert_eq!(
            brokerage_outline_ids(app.editor_state.document.rope()),
            Some(std::collections::BTreeSet::from(["blk_head_2".into()])),
            "whole-document separator totals and heading IDs are unchanged"
        );
        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        let error = response
            .get("error")
            .expect("moved preamble row IDs require a fresh outline");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1001));
        assert!(error
            .get("message")
            .and_then(JsonValue::as_str)
            .is_some_and(|message| message.contains("block IDs may have changed")));
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-preamble-end-row-omitted - keep end-exclusive row projection and blk_line_1 is absent although its text changed.
    // traceability: F-024-EVT-02 - a replacement that removes text from the following row reports that row even when the inserted range ends at its start.
    fn brokerage_changes_since_reports_preamble_row_changed_at_collapsed_end() {
        let (mut app, _dir) = create_test_app("a\nbc\n# H\n");
        commit_brokerage_replace(&mut app, 0, 3, "a\n", "collapsed-preamble-end");

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        assert!(response.get("error").is_none(), "{response:?}");
        let blocks = response
            .get("changed_blocks")
            .and_then(JsonValue::as_array)
            .expect("successful response contains changed blocks");
        let block_ids = blocks
            .iter()
            .filter_map(JsonValue::as_str)
            .collect::<Vec<_>>();
        assert!(block_ids.contains(&"blk_line_0"));
        assert!(
            block_ids.contains(&"blk_line_1"),
            "old row 1 changed from 'bc' to 'c' even though the inserted range ends at its start: {block_ids:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-heading-collapsed-start-omitted - omit the include_end_row equality case and this exact replacement omits blk_head_2.
    // traceability: F-024-EVT-02 - a replacement collapsing onto a heading start still reports that heading block.
    fn brokerage_changes_since_reports_heading_at_collapsed_replacement_start() {
        let (mut app, _dir) = create_test_app("# A\nfoo\n## B\n");
        // "o\n#" is replaced by "X\n"; the resulting "# B" begins exactly at
        // the changed range's end, so it must remain in the exact projection.
        commit_brokerage_replace(&mut app, 6, 9, "X\n", "collapse-onto-heading-start");

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        assert_eq!(
            response
                .get("changed_blocks")
                .and_then(JsonValue::as_array)
                .map(|blocks| blocks
                    .iter()
                    .filter_map(JsonValue::as_str)
                    .collect::<Vec<_>>()),
            Some(vec!["blk_head_0", "blk_head_2"]),
            "the changed block and the heading whose start equals the collapsed range end are both reported"
        );
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-replay-work-unbounded - remove the replay work budget check and this large-history request is accepted instead of refused.
    // traceability: F-024-EVT-02 - read-only history projection has a bounded editor-thread work budget.
    fn brokerage_changes_since_refuses_history_over_replay_work_budget() {
        let source = "x".repeat(MAX_BROKERAGE_DOCUMENT_BYTES);
        let (mut app, _dir) = create_test_app(&source);
        for index in 0..20 {
            commit_brokerage_replace(
                &mut app,
                index,
                index + 1,
                "y",
                &format!("bounded-history-{index}"),
            );
        }

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        let error = response
            .get("error")
            .expect("large replay history must be refused before rescanning");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1006));
        assert!(error
            .get("message")
            .and_then(JsonValue::as_str)
            .is_some_and(|message| message.contains("replay work limit")));
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-crlf-split-merge-cancel - compare separator signatures only once after a revision and this paired transaction is accepted.
    // traceability: F-024-EVT-02 - intermediate CRLF boundary changes invalidate row identities even when a transaction later restores aggregate counts.
    fn brokerage_changes_since_refuses_crlf_split_and_merge_in_one_transaction() {
        let source = "a\r\nb\rx\nc\n# H\n";
        let (mut app, _dir) = create_test_app(source);
        let split = AnchorId("split-crlf-pair".into());
        let delete_start = AnchorId("delete-crlf-pair-start".into());
        let delete_end = AnchorId("delete-crlf-pair-end".into());
        app.editor_state.anchors.insert_byte_offset(&split.0, 2);
        app.editor_state
            .anchors
            .insert_byte_offset(&delete_start.0, 5);
        app.editor_state
            .anchors
            .insert_byte_offset(&delete_end.0, 6);
        let transaction = Transaction {
            id: TransactionId("split-and-merge-crlf-in-one-revision".into()),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops: vec![
                EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id: split,
                        affinity: Affinity::After,
                    },
                    text: "y".into(),
                },
                EditOp::ReplaceRange {
                    range: AnchorRange {
                        start: AnchorRef {
                            anchor_id: delete_start,
                            affinity: Affinity::Before,
                        },
                        end: AnchorRef {
                            anchor_id: delete_end,
                            affinity: Affinity::After,
                        },
                    },
                    text: String::new(),
                },
            ],
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("paired boundary transaction commits");

        assert_eq!(app.editor_state.document.rope().len_lines(), 5);
        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        let error = response
            .get("error")
            .expect("intermediate split/merge must invalidate old row identities");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1001));
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-line-id-stability-accepted - permit a removed heading ID and the required stale response is lost.
    // traceability: F-024-EVT-02 - a removed heading ID requires a fresh outline.
    fn brokerage_changes_since_refuses_when_a_heading_disappears() {
        use editxr_document::{Affinity, AnchorId, AnchorRef, EditOp, TransactionId};

        let (mut app, _dir) = create_test_app("# A\n# B\n");
        let start = AnchorId("delete-heading-start".into());
        let end = AnchorId("delete-heading-end".into());
        app.editor_state.anchors.insert_byte_offset(&start.0, 4);
        app.editor_state.anchors.insert_byte_offset(&end.0, 7);
        let transaction = Transaction {
            id: TransactionId("delete-heading".into()),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops: vec![EditOp::DeleteRange {
                range: editxr_document::AnchorRange {
                    start: AnchorRef {
                        anchor_id: start,
                        affinity: Affinity::Before,
                    },
                    end: AnchorRef {
                        anchor_id: end,
                        affinity: Affinity::After,
                    },
                },
            }],
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("delete heading transaction commits");

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        let error = response
            .get("error")
            .expect("removed heading IDs require a fresh outline");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1001));
        assert!(error
            .get("message")
            .and_then(JsonValue::as_str)
            .is_some_and(|message| message.contains("block IDs may have changed")));
    }

    #[cfg(unix)]
    // mutant: M416-edit-limit-callsite-bypassed - omit the accumulated work-limit check.
    #[test]
    // traceability: F-024-EVT-02 - the live host enforces the edit-work limit.
    fn brokerage_changes_since_enforces_edit_limit_at_host_call_site() {
        use editxr_document::EditOp;

        let (mut app, _dir) = create_test_app("# A\n");
        let ops = (0..=MAX_BROKERAGE_EDITS)
            .map(|index| {
                let anchor_id = AnchorId(format!("edit-limit-{index}"));
                app.editor_state.anchors.insert_byte_offset(&anchor_id.0, 0);
                EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id,
                        affinity: Affinity::After,
                    },
                    text: "x".into(),
                }
            })
            .collect();
        let transaction = Transaction {
            id: TransactionId("edit-limit-boundary".into()),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops,
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("129 non-overlapping insertions form one transaction");

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        let error = response.get("error").expect("edit work must be bounded");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1006));
        assert!(error
            .get("message")
            .and_then(JsonValue::as_str)
            .is_some_and(|message| message.contains("128-edit")));
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-block-limit-bypassed - omit the final changed-block bound and the 129-block refusal fails.
    // traceability: F-024-EVT-02 - the live host bounds the final changed-block set.
    fn brokerage_changes_since_bounds_combined_preamble_and_heading_ids() {
        use editxr_document::{Affinity, AnchorId, AnchorRange, AnchorRef, EditOp};

        let original = brokerage_headings_source(MAX_BROKERAGE_BLOCKS);
        let original = format!("intro\n{original}");
        let replacement = (0..MAX_BROKERAGE_BLOCKS).fold(String::new(), |mut source, index| {
            use std::fmt::Write as _;
            writeln!(&mut source, "# Replaced {index}").expect("write to String");
            source
        });
        let (mut app, _dir) = create_test_app(&original);
        // Add one changed paragraph block without shifting any line-indexed IDs.
        commit_brokerage_insert(&mut app, 0, "X", "block-limit-paragraph");
        let current_len = app.editor_state.document.rope().len_bytes();
        let start = AnchorId("block-limit-start".into());
        let end = AnchorId("block-limit-end".into());
        app.editor_state.anchors.insert_byte_offset(&start.0, 7);
        app.editor_state
            .anchors
            .insert_byte_offset(&end.0, current_len);
        let transaction = Transaction {
            id: TransactionId("block-limit-boundary".into()),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops: vec![EditOp::ReplaceRange {
                range: AnchorRange {
                    start: AnchorRef {
                        anchor_id: start,
                        affinity: Affinity::Before,
                    },
                    end: AnchorRef {
                        anchor_id: end,
                        affinity: Affinity::After,
                    },
                },
                text: replacement,
            }],
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("one replacement changes 128 heading blocks");

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        let error = response
            .get("error")
            .expect("changed block IDs must be bounded");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1006));
        assert!(error
            .get("message")
            .and_then(JsonValue::as_str)
            .is_some_and(|message| message.contains("128-block")));
    }

    #[cfg(unix)]
    // mutant: M416-history-exact-byte-limit-exclusive - use >= and the exact-limit base is refused.
    // traceability: F-024-EVT-02 - historical base replay accepts the exact byte limit.
    #[test]
    fn brokerage_changes_since_accepts_historical_base_at_exact_document_limit() {
        use editxr_document::EditOp;

        let suffix = "\n# Stable\n";
        let prefix_len = MAX_BROKERAGE_DOCUMENT_BYTES - suffix.len();
        let source = format!("{}{suffix}", "x".repeat(prefix_len));
        assert_eq!(source.len(), MAX_BROKERAGE_DOCUMENT_BYTES);
        let (mut app, _dir) = create_test_app(&source);
        let start = AnchorId("exact-base-start".into());
        let end = AnchorId("exact-base-end".into());
        app.editor_state.anchors.insert_byte_offset(&start.0, 0);
        app.editor_state
            .anchors
            .insert_byte_offset(&end.0, prefix_len);
        let transaction = Transaction {
            id: TransactionId("exact-base-delete".into()),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops: vec![EditOp::ReplaceRange {
                range: editxr_document::AnchorRange {
                    start: AnchorRef {
                        anchor_id: start,
                        affinity: Affinity::Before,
                    },
                    end: AnchorRef {
                        anchor_id: end,
                        affinity: Affinity::After,
                    },
                },
                text: "short".into(),
            }],
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("the current document is small after replacement");
        app.editor_state.degradation.large_file_mode = false;

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        assert!(response.get("error").is_none(), "{response:?}");
        assert_eq!(
            response.get("current_revision").and_then(JsonValue::as_i64),
            Some(1)
        );
    }

    #[cfg(unix)]
    // mutant: M416-history-over-limit-accepted - drop the restored-base cap and the 1-byte-over base is accepted.
    // traceability: F-024-EVT-02 - base replay refuses growth beyond the bounded source size.
    #[test]
    fn brokerage_changes_since_refuses_historical_base_one_byte_over_document_limit() {
        use editxr_document::{Affinity, AnchorId, AnchorRange, AnchorRef, EditOp};

        let suffix = "\n# Stable\n";
        let prefix_len = MAX_BROKERAGE_DOCUMENT_BYTES + 1 - suffix.len();
        let original = format!("{}{suffix}", "x".repeat(prefix_len));
        assert_eq!(original.len(), MAX_BROKERAGE_DOCUMENT_BYTES + 1);
        let (mut app, _dir) = create_test_app(&original);
        let start = AnchorId("large-base-start".into());
        let end = AnchorId("large-base-end".into());
        app.editor_state.anchors.insert_byte_offset(&start.0, 0);
        app.editor_state
            .anchors
            .insert_byte_offset(&end.0, prefix_len);
        let transaction = Transaction {
            id: TransactionId("large-base-delete".into()),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops: vec![EditOp::ReplaceRange {
                range: AnchorRange {
                    start: AnchorRef {
                        anchor_id: start,
                        affinity: Affinity::Before,
                    },
                    end: AnchorRef {
                        anchor_id: end,
                        affinity: Affinity::After,
                    },
                },
                text: "short".into(),
            }],
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("current document shrinks below the host request bound");
        // Isolate the historical replay budget from the large-file-mode gate:
        // this test exercises a stale response after the oversized paragraph
        // has already been reduced to a small live document.
        app.editor_state.degradation.large_file_mode = false;

        let response = request_brokerage_changes(&mut app, BufferRevision::INITIAL);
        let error = response
            .get("error")
            .expect("oversized historical replay must be refused before allocation");
        assert_eq!(error.get("code").and_then(JsonValue::as_i64), Some(1001));
        assert!(error
            .get("message")
            .and_then(JsonValue::as_str)
            .is_some_and(|message| message.contains("block IDs may have changed")));
    }

    #[cfg(unix)]
    #[test]
    // mutant: M416-base-outline-extractor-diverged - use different heading extraction and the ID-set equality fails.
    // traceability: F-024-EVT-02 - stale ID checks use the exact production outline extractor.
    fn brokerage_base_ids_match_reducer_outline_ids_for_markdown_edge_cases() {
        let source =
            "intro\n# Heading\n```md\n# Fenced\n```\n    # Indented\n#\tTab\nSetext\n---\n";
        let (_app, _dir) = create_test_app(source);
        let rope = editxr_document::DocumentRope::from_bytes(source.as_bytes())
            .expect("fixture is valid UTF-8");
        let ids = brokerage_outline_ids(&rope).expect("small fixture is within the outline bound");
        let expected = editxr_core::outline::headings(&rope)
            .into_iter()
            .map(|heading| heading.block_id)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(ids, expected);
        assert!(ids.contains("blk_head_1"));
        assert!(ids.contains("blk_head_3"));
        assert!(ids.contains("blk_head_5"));
        assert!(!ids.contains("blk_head_7"));
    }

    #[cfg(unix)]
    fn commit_brokerage_insert(app: &mut EditorApp, offset: usize, text: &str, id: &str) {
        use editxr_document::EditOp;

        let anchor_id = AnchorId(format!("brokerage-{id}"));
        app.editor_state
            .anchors
            .insert_byte_offset(&anchor_id.0, offset);
        let transaction = Transaction {
            id: TransactionId(format!("brokerage-{id}")),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops: vec![EditOp::InsertText {
                at: AnchorRef {
                    anchor_id,
                    affinity: Affinity::After,
                },
                text: text.into(),
            }],
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("test insertion commits");
    }

    #[cfg(unix)]
    fn commit_brokerage_multi_insert(app: &mut EditorApp, inserts: &[(usize, &str)], id: &str) {
        use editxr_document::EditOp;

        let ops = inserts
            .iter()
            .enumerate()
            .map(|(index, (offset, text))| {
                let anchor_id = AnchorId(format!("brokerage-{id}-{index}"));
                app.editor_state
                    .anchors
                    .insert_byte_offset(&anchor_id.0, *offset);
                EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id,
                        affinity: Affinity::After,
                    },
                    text: (*text).into(),
                }
            })
            .collect();
        let transaction = Transaction {
            id: TransactionId(format!("brokerage-{id}")),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops,
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("test multi-insert transaction commits");
    }

    #[cfg(unix)]
    fn commit_brokerage_insert_batch(app: &mut EditorApp, start: usize, count: usize, id: &str) {
        use editxr_document::EditOp;

        let ops = (0..count)
            .map(|index| {
                let anchor_id = AnchorId(format!("brokerage-{id}-{index}"));
                app.editor_state
                    .anchors
                    .insert_byte_offset(&anchor_id.0, start + index * 2);
                EditOp::InsertText {
                    at: AnchorRef {
                        anchor_id,
                        affinity: Affinity::After,
                    },
                    text: "x".into(),
                }
            })
            .collect();
        let transaction = Transaction {
            id: TransactionId(format!("brokerage-{id}")),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops,
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("test insertion batch commits");
    }

    #[cfg(unix)]
    fn commit_brokerage_replace(
        app: &mut EditorApp,
        start_offset: usize,
        end_offset: usize,
        text: &str,
        id: &str,
    ) {
        use editxr_document::{Affinity, AnchorId, AnchorRange, AnchorRef, EditOp};

        let start = AnchorId(format!("brokerage-{id}-start"));
        let end = AnchorId(format!("brokerage-{id}-end"));
        app.editor_state
            .anchors
            .insert_byte_offset(&start.0, start_offset);
        app.editor_state
            .anchors
            .insert_byte_offset(&end.0, end_offset);
        let transaction = Transaction {
            id: TransactionId(format!("brokerage-{id}")),
            origin: MutationOrigin::HumanInput,
            base_revision: app.editor_state.document.revision(),
            ops: vec![EditOp::ReplaceRange {
                range: AnchorRange {
                    start: AnchorRef {
                        anchor_id: start,
                        affinity: Affinity::Before,
                    },
                    end: AnchorRef {
                        anchor_id: end,
                        affinity: Affinity::After,
                    },
                },
                text: text.into(),
            }],
            metadata: TransactionMetadata::default(),
        };
        app.editor_state
            .document
            .commit(&transaction, &mut app.editor_state.anchors)
            .expect("test replacement commits");
    }

    #[cfg(unix)]
    fn request_brokerage_changes(
        app: &mut EditorApp,
        since_revision: BufferRevision,
    ) -> editxr_ipc::json::JsonValue {
        use editxr_core::command::RpcRequest;
        use editxr_document::ClientId;
        use editxr_ipc::json::JsonValue;
        use editxr_ipc::IpcRequest;
        use std::sync::mpsc;

        let (sink, inbox) = mpsc::sync_channel(1);
        app.attach_ipc(crate::ipc_host::IpcHost::new(None, inbox));
        let (reply, answer) = mpsc::sync_channel(1);
        sink.try_send(IpcRequest {
            client_id: ClientId("brokerage-host-test".into()),
            request_id: "changes-since-test".into(),
            request: RpcRequest::DocumentChangesSince { since_revision },
            reply,
        })
        .expect("queue changes_since call on the editor IPC host");
        app.drain_ipc_requests();
        JsonValue::parse(&answer.try_recv().expect("host responds to changes_since"))
            .expect("host response is valid JSON")
    }

    // mutant: M416-shutdown-skips-brokerage-drain - remove the shutdown drain call and the queued response assertion fails.
    // traceability: F-024-EVT-02 - shutdown drains a queued changes_since read through the same live brokerage path before closing the IPC host.
    #[cfg(unix)]
    #[test]
    fn shutdown_ipc_drains_queued_brokerage_read_before_close() {
        use editxr_core::command::RpcRequest;
        use editxr_document::{BufferRevision, ClientId};
        use editxr_ipc::IpcRequest;
        use std::sync::mpsc;

        let (mut app, _dir) = create_test_app("# Heading\nbody\n");
        let (sink, inbox) = mpsc::sync_channel(1);
        app.attach_ipc(crate::ipc_host::IpcHost::new(None, inbox));
        let (reply, answer) = mpsc::sync_channel(1);
        sink.try_send(IpcRequest {
            client_id: ClientId("shutdown-brokerage-test".into()),
            request_id: "shutdown-read".into(),
            request: RpcRequest::DocumentChangesSince {
                since_revision: BufferRevision::INITIAL,
            },
            reply,
        })
        .expect("queue the brokerage read before shutdown");

        app.shutdown_ipc();

        let body = answer
            .try_recv()
            .expect("shutdown must answer the queued brokerage read");
        let response =
            editxr_ipc::json::JsonValue::parse(&body).expect("shutdown response is valid JSON");
        assert_eq!(
            response
                .get("current_revision")
                .and_then(editxr_ipc::json::JsonValue::as_u64),
            Some(0),
            "shutdown must route the request through the brokerage response"
        );
        assert!(app.ipc.is_none(), "shutdown closes the host after draining");
    }

    #[cfg(unix)]
    fn brokerage_headings_source(count: usize) -> String {
        use std::fmt::Write as _;

        let mut source = String::new();
        for index in 0..count {
            writeln!(source, "# Heading {index}").expect("writing to a String cannot fail");
        }
        source
    }
