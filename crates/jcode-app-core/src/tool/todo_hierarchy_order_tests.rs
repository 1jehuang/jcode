// Purpose: Test that hierarchical todo input keeps declared order and rejects empty ids.
use super::*;

#[test]
fn hierarchy_preserves_declared_order_and_rejects_empty_ids() {
    let item = |id: &str| json!({"id":id,"content":id,"status":"pending","priority":"high"});
    let input = json!({"phases":[
        {"phase":2,"lanes":[{"lane":"one","items":[item("a"),item("b")]},{"lane":"two","items":[item("c")]}]},
        {"phase":1,"lanes":[{"lane":"one","items":[item("d")]}]}
    ]});
    let todos = parse_todo_input(input).unwrap().todos.unwrap();
    assert_eq!(
        todos.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        ["a", "b", "c", "d"]
    );
    assert_eq!(
        todos.iter().map(|t| t.stage).collect::<Vec<_>>(),
        [Some(2), Some(2), Some(2), Some(1)]
    );
    for id in ["", " "] {
        assert!(
            parse_todo_input(
                json!({"phases":[{"phase":1,"lanes":[{"lane":"work","items":[item(id)]}]}]})
            )
            .is_err()
        );
    }
    let patched = apply_todo_patch(
        json!({"add":[{
            "id":"a","content":"A","status":"pending","priority":"high",
            "phase":1,"stage":1,"lane":"work","group":"work"
        }]}),
        || json!([]),
    )
    .unwrap();
    assert_eq!(
        parse_todo_input(patched).unwrap().todos.unwrap()[0].stage,
        Some(1)
    );
}
