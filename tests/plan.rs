mod common;

#[test]
fn hand_built_order_plan_matches_snapshot() {
    assert_eq!(
        common::hand_built_order().to_string(),
        include_str!("fixtures/order-plan.txt"),
    );
}

#[test]
fn parser_and_binder_reproduce_hand_built_order_plan() {
    let parsed = santaql::compile(
        include_str!("../examples/order.santaql"),
        &common::order_catalog(),
    )
    .expect("canonical query binds");
    assert_eq!(parsed, common::hand_built_order());
}

#[test]
fn binding_errors_are_detected_without_input_rows() {
    let catalog = common::order_catalog();
    for (query, expected) in [
        ("Order { x: lineItems.missing }", "cannot resolve field"),
        ("Order { id, id }", "duplicate output field"),
        ("Order { ...customer, name: id }", "duplicate output field"),
        ("Order { newId: id, copy: newId }", "unknown input field"),
        (
            "Order { id } as Ids Ids { customer }",
            "unknown input field",
        ),
        ("Order [o] { lineItems [o] { sku } }", "conflicts"),
        (
            "Order { lineItems [li] { sku }, x: li.sku }",
            "unknown input field",
        ),
        ("Order { lineItems { orderId: id } }", "unknown input field"),
        ("Order | unnest id as item", "unnest requires a List"),
        ("Order | filter id", "expected a Boolean"),
        ("Order | filter 1 < 2 < 3", "cannot be chained"),
        (
            "Order { x: 9223372036854775807 + 1 }",
            "Integer constant overflows",
        ),
        ("Order { x: false and id }", "expected a Boolean"),
        ("Order.lineItems", "expected a pipeline stage"),
        ("Order | limit -1", "requires a nonnegative integer"),
        (
            "Order { x: 999999999999999999999999999999.0 }",
            "Decimal literal is out of range",
        ),
    ] {
        let error = santaql::compile(query, &catalog).expect_err(query);
        assert!(error.to_string().contains(expected), "{query}: {error}");
    }
}

#[test]
fn an_inner_field_can_make_an_outer_alias_reference_ambiguous() {
    use santaql::plan::*;
    let mut catalog = common::order_catalog();
    let order = catalog.get_mut("Order").unwrap();
    let Kind::List(items) = &mut order
        .iter_mut()
        .find(|field| field.name == "lineItems")
        .unwrap()
        .ty
        .kind
    else {
        panic!("expected List")
    };
    let Kind::Object(fields) = &mut items.kind else {
        panic!("expected Object")
    };
    fields.push(Field::new(
        "o",
        Type::object(vec![Field::new("id", Type::new(Kind::String, false))], true),
    ));
    assert!(santaql::compile("Order [o] { lineItems { sku } }", &catalog).is_ok());
    let error = santaql::compile("Order [o] { lineItems { key: o.id } }", &catalog).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("ambiguous field or enclosing alias")
    );
}
