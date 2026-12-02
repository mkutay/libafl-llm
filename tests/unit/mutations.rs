use super::*;
fn seed() -> Vec<u8> {
    let rows = [
        json!({"meta":{"format":{"version":"3.1.0"}}}),
        json!({"il":1,"succ":0}),
        json!({"ie":0,"sort":1}),
        json!({"ie":1,"bvar":0}),
        json!({"ie":2,"bvar":1}),
        json!({"ie":3,"forallE":{"name":0,"type":1,"body":2,"binderInfo":"default"}}),
        json!({"ie":4,"forallE":{"name":0,"type":0,"body":3,"binderInfo":"default"}}),
        json!({"ie":5,"lam":{"name":0,"type":1,"body":1,"binderInfo":"default"}}),
        json!({"ie":6,"lam":{"name":0,"type":0,"body":5,"binderInfo":"default"}}),
        json!({"def":{"name":0,"type":4,"value":6}}),
    ];
    rows.into_iter()
        .map(|r| format!("{r}\n"))
        .collect::<String>()
        .into_bytes()
}
#[test]
fn internal_wrapper_preserves_prefix_type_and_outer_variable_indices() {
    let bytes = seed();
    let graph = Graph::parse(&bytes).unwrap();
    let site = graph
        .sites()
        .unwrap()
        .into_iter()
        .find(|s| s.depth == 2)
        .unwrap();
    let child = graph.clone().mutate(&site, "beta").unwrap().unwrap();
    assert!(child.starts_with(&graph.prefix));
    let mutated = Graph::parse(&child).unwrap();
    assert_eq!(mutated.declaration["def"]["type"], 4);
    let root = mutated.declaration["def"]["value"].as_u64().unwrap();
    let replacement = mutated.locate(root, &site.path).unwrap();
    let app = mutated.expr(replacement).unwrap();
    let lambda = mutated.expr(app["app"]["fn"].as_u64().unwrap()).unwrap();
    assert_eq!(lambda["lam"]["type"], 2);
    assert_eq!(app["app"]["arg"], 1);
    assert!(graph.clone().mutate(&site, "var-0").unwrap().is_none());
    assert!(graph.mutate(&site, "var-2").is_err());
}
