use form_mermaid::{Edge, MAX_INPUT, Point, Shape, layout};

#[test]
fn parallel_edges_and_loop_keep_their_own_routes_and_labels() {
    let scene = layout(include_str!("fixtures/labels.mmd")).unwrap();
    assert_eq!((scene.width, scene.height), (91., 62.)); // not the 364 x 248 pixel dimensions
    let input = &scene.nodes[0];
    assert_eq!(input.shape, Shape::Circle);
    assert_eq!(input.center, Point { x: 16., y: 36. });
    assert_eq!((input.width, input.height), (16., 16.));
    let associations: Vec<_> = scene
        .edges
        .iter()
        .map(|e| (e.from, e.to, e.label.as_ref().unwrap().text.as_str()))
        .collect();
    assert_eq!(
        associations,
        [
            (0, 1, "Go"),
            (0, 1, "Again"),
            (1, 1, "Retry"),
            (1, 0, "Back")
        ]
    );
    assert_eq!(scene.edges[0].points.len(), 2);
    let again = &scene.edges[1];
    assert_eq!(
        again.points,
        [(16., 44.), (16., 51.), (66., 51.), (66., 42.)].map(|(x, y)| Point { x, y })
    );
    let label = again.label.as_ref().unwrap();
    assert_eq!(label.shape, Shape::Rect { radius: 1.5 });
    assert_eq!(label.center, Point { x: 39., y: 51. });
    assert_eq!((label.width, label.height), (14., 6.));
}

#[test]
fn diamond_and_sparse_labels_use_form_ids_not_drawing_order() {
    let scene = layout(include_str!("fixtures/retry.mmd")).unwrap();
    let ready = &scene.nodes[1];
    assert_eq!(ready.shape, Shape::Diamond);
    assert_eq!(ready.center, Point { x: 62., y: 22. });
    assert_eq!((ready.width, ready.height), (28., 20.));
    assert!(scene.edges[0].label.is_none());
    assert_eq!(scene.edges[1].label.as_ref().unwrap().text, "Yes");
    assert_eq!(scene.nodes[scene.edges[1].to].text, "Done");
    assert_eq!(scene.edges[2].label.as_ref().unwrap().text, "No");
    assert_eq!(scene.nodes[scene.edges[2].to].text, "Retry");
}

#[test]
fn escaped_text_is_decoded_once_and_is_never_markup() {
    let scene = layout(r#"graph LR; A["x < y & z"] -->|"a > b & c"| B("It's [OK]!")"#).unwrap();
    assert_eq!(scene.nodes[0].text, "x < y & z");
    assert_eq!(scene.nodes[1].text, "It's [OK]!");
    assert_eq!(scene.edges[0].label.as_ref().unwrap().text, "a > b & c");
    let literal = layout(r#"graph TB; A["<g/> &lt;"]"#).unwrap();
    assert_eq!(literal.nodes[0].text, "<g/> &lt;");
}

#[test]
fn all_link_styles_and_rectangle_radii_survive() {
    let style = |e: &Edge| (e.start_arrow, e.end_arrow, e.dashed, e.thick);
    let inbox = layout("flowchart RL\nInbox[Inbox] -.-> Draft[Draft] ==> Sent((Sent))\n").unwrap();
    assert_eq!(style(&inbox.edges[0]), (false, true, true, false));
    assert_eq!(style(&inbox.edges[1]), (false, true, false, true));
    let sync = layout("graph LR\nphone[Phone] <--> cache(Cache)\n").unwrap();
    assert_eq!(style(&sync.edges[0]), (true, true, false, false));
    let tabs = layout("flowchart\tTB\r\n%% Active tabs\r\n\tHome --- open-tab\r\nHome --- x2\r\n")
        .unwrap();
    assert_eq!(style(&tabs.edges[0]), (false, false, false, false));
    let upload = layout("flowchart BT\nPick([Photo]) --> Crop(Edit) --> Save[Upload]\n").unwrap();
    assert_eq!(style(&upload.edges[0]), (false, true, false, false));
    for (node, radius) in upload.nodes.iter().zip([6., 2., 0.]) {
        assert_eq!(node.shape, Shape::Rect { radius });
    }
}

#[test]
fn reference_canvases_include_isolated_nodes_cycles_and_disconnected_graphs() {
    for (src, size, counts) in [
        (include_str!("fixtures/build.mmd"), (71., 163.), (7, 9)),
        ("flowchart TB\nA-->B\n", (40., 56.), (2, 1)),
        ("graph TD; A-->B-->C", (40., 84.), (3, 2)),
        ("flowchart BT\ncount((3))\n", (32., 32.), (1, 0)),
        ("flowchart LR\nA(Refresh) -->|5s| A\n", (40., 38.), (1, 1)),
        (
            "flowchart BT\nA[Edit] --> B[Preview] --> C[Share] --> A\n",
            (48., 84.),
            (3, 3),
        ),
        ("graph TB; A --> B; C --> D; E[Help]\n", (116., 56.), (5, 2)),
        (
            "graph RL; tab_1 --> tab-2; tab_1[View]; tab-2(View); Other\n",
            (80., 64.),
            (3, 1),
        ),
        (
            "flowchart TB\nA{Online?} -- yes --> B[Sync]\nA -- no --> C[Wait]\nB --> D([Done])\nC --> D\n",
            (68., 92.),
            (4, 4),
        ),
    ] {
        let scene = layout(src).unwrap_or_else(|| panic!("rejected {src}"));
        assert_eq!((scene.width, scene.height), size, "{src}");
        assert_eq!((scene.nodes.len(), scene.edges.len()), counts, "{src}");
    }
}

#[test]
fn rejected_source_never_yields_a_partial_scene_or_loads_svg() {
    for src in [
        "flowchart TB\n%% no nodes\n",
        "graph LR; A --> B; B -->",
        "flowchart TB\nA[\"missing end] --> B\n",
        "flowchart LR\nA[Café] --> B\n",
        "graph TD\nsubgraph Menu\nA --> B\nend\n",
        "sequenceDiagram\nApp->>Store: Save\n",
        include_str!("fixtures/retry.svg"),
    ] {
        assert!(layout(src).is_none(), "{src}");
    }
    assert!(layout(&format!("graph LR; A\n%%{}", " ".repeat(MAX_INPUT))).is_none());
}

#[test]
fn large_cycle_survives_through_the_phone_scene_decoder() {
    let scene = layout(include_str!("fixtures/chat.mmd")).unwrap();
    assert_eq!((scene.width, scene.height), (210., 384.));
    assert_eq!((scene.nodes.len(), scene.edges.len()), (14, 17));
    let back = &scene.edges[16];
    assert_eq!((back.from, back.to), (13, 0));
    assert_eq!(scene.nodes[back.to].text, "You ask Jcode a question");
    assert_eq!(back.points.len(), 4);
    assert_eq!(scene.edges[2].label.as_ref().unwrap().text, "No");
}

#[test]
fn many_singleton_ranks_do_not_rebuild_every_bit_prefix() {
    let names = (0..120).map(|i| format!("N{i}")).collect::<Vec<_>>();
    let scene = layout(&format!("graph TB; {}", names.join("-->"))).unwrap();
    assert_eq!(scene.nodes.len(), names.len());
    assert_eq!(scene.edges.len(), names.len() - 1);
    for (i, edge) in scene.edges.iter().enumerate() {
        assert_eq!((edge.from, edge.to), (i, i + 1));
    }
}
