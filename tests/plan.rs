mod common;

#[test]
fn hand_built_order_plan_matches_snapshot() {
    assert_eq!(
        common::hand_built_order().to_string(),
        include_str!("fixtures/order-plan.txt"),
    );
}
