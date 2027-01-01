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
        ("Order | expand id as item", "expand requires a List"),
        ("Order | filter id", "expected a Boolean"),
        ("Order | filter 1 < 2 < 3", "cannot be chained"),
        (
            "Order { x: 9223372036854775807 + 1 }",
            "Integer constant overflows",
        ),
        ("Order { x: false and id }", "expected a Boolean"),
        ("Order.lineItems", "expected a pipeline stage"),
        ("Order { id }.id", "expected a pipeline stage"),
        ("Order [id] { id }", "conflicts"),
        ("Order [o] { o }", "unknown input field"),
        ("Order [o] { id } { copy: o.id }", "unknown input field"),
        ("Order { customer [c] { name } }", "singular receiver"),
        ("Order { lineItems li { sku } }", "List element"),
        ("Order { x: id.city }", "cannot resolve field"),
        (
            "Order { x: lineItems + lineItems }",
            "arithmetic requires numbers",
        ),
        (r#"Order { x: "200" + 2 }"#, "incompatible value types"),
        ("Order { x: 10.5 // 2 }", "require Integer operands"),
        ("Order { x: 10 % 2.0 }", "require Integer operands"),
        ("Order { x: id is null == true }", "cannot be chained"),
        ("Order as Order Order", "already defined"),
        ("Order as Saved Order as Saved Saved", "already defined"),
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
fn invalid_projection_and_document_forms_are_rejected() {
    let catalog = common::order_catalog();
    for query in [
        "Order {}",
        "Order { customer.name }",
        "Order { id\ncustomer }",
        "Order { items: (Order { id }) }",
        "Order { items: (lineItems | filter true) }",
        "Order { id } as Saved",
    ] {
        santaql::compile(query, &catalog).expect_err(query);
    }
}

#[test]
fn aliases_with_and_without_as_bind_the_same_plan() {
    let catalog = common::order_catalog();
    let short = "Order [o] | filter o.id is not null {
        customer c { label: c.name }, lineItems [i] { parent: o.id, sku: i.sku }
    }";
    let explicit = "Order as [o] | filter o.id is not null {
        customer as c { label: c.name }, lineItems as [i] { parent: o.id, sku: i.sku }
    }";
    assert_eq!(
        santaql::compile(short, &catalog).unwrap(),
        santaql::compile(explicit, &catalog).unwrap()
    );
}

#[test]
fn group_by_emits_keys_before_aggregates_and_supports_both_alias_forms() {
    let catalog = common::order_catalog();
    let bind = |query| santaql::compile(query, &catalog).unwrap();
    let plan = bind("Order | group by id orderId, customer.name { rows: count() }");
    assert_eq!(
        plan.schema
            .iter()
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>(),
        ["orderId", "name", "rows"]
    );
    assert_eq!(
        plan,
        bind("Order | group by id as orderId, customer.name as name { rows: count() }")
    );
    assert_eq!(
        plan,
        bind("Order | group { orderId: id, name: customer.name } { rows: count() }")
    );
}

#[test]
fn grouped_paths_use_the_final_identifier_unless_aliased() {
    let catalog = common::order_catalog();
    let bind = |key: &str| {
        santaql::compile(
            &format!("Order | expand lineItems as item | group by {key} {{ rows: count() }}"),
            &catalog,
        )
        .unwrap()
    };
    assert_eq!(bind("item.sku").schema[0].name, "sku");
    assert_eq!(bind("item.sku product"), bind("item.sku as product"));
    assert_eq!(bind("item.sku as `item.sku`").schema[0].name, "item.sku");
    let clash = "Order | expand lineItems as item | expand item.shipments as shipment
                 | group by item.qty, shipment.qty { rows: count() }";
    let err = santaql::compile(clash, &catalog).unwrap_err();
    assert!(
        err.to_string().contains("duplicate output field \"qty\""),
        "{err}"
    );
    let distinct = clash.replace(
        "item.qty, shipment.qty",
        "item.qty ordered, shipment.qty shipped",
    );
    santaql::compile(&distinct, &catalog).unwrap();
}

#[test]
fn grouping_checks_the_resolved_type_of_every_key() {
    let catalog = common::order_catalog();
    for (query, hint) in [
        ("Order | group by customer { n: count() }", "Object"),
        ("Order [o] | group by o as whole { n: count() }", "Object"),
        ("Order | group by id, lineItems { n: count() }", "expand"),
        (
            "Order | group by lineItems.sku codes { n: count() }",
            "expand",
        ),
        (
            "Order | group by lineItems.shipments.qty { n: count() }",
            "expand",
        ),
        (
            "Order | expand lineItems as i | group by i { n: count() }",
            "Object",
        ),
        (
            "Order | expand lineItems as i | group by i.shipments.qty { n: count() }",
            "expand",
        ),
        ("Order | group { lineItems } { n: count() }", "expand"),
        (
            "Order | group by null missing { n: count() }",
            "known scalar type",
        ),
    ] {
        let message = santaql::compile(query, &catalog)
            .expect_err(query)
            .to_string();
        assert!(
            message.contains("must be scalar") && message.contains(hint),
            "{query}: {message}"
        );
    }
    santaql::compile(
        "Order | group by customer.name, length(lineItems) size, id is null missing, 0.5 rate
         { n: count() }",
        &catalog,
    )
    .unwrap();
}

#[test]
fn group_by_rejects_invalid_keys_and_repeated_output_fields() {
    let catalog = common::order_catalog();
    for (query, expected) in [
        ("Order | group by { rows: count() }", "expected a value"),
        ("Order | group by id, { rows: count() }", "expected a value"),
        ("Order | group by id as { rows: count() }", "identifier"),
        (
            "Order | group by length(id) { rows: count() }",
            "requires an alias",
        ),
        (
            "Order | group by id k, customer.name k { rows: count() }",
            "duplicate output field",
        ),
        (
            "Order | group by id k { k, rows: count() }",
            "already in the output",
        ),
        (
            "Order | group by id k { k: count() }",
            "duplicate output field",
        ),
        (
            "Order | group by id k { rows: count() } { id }",
            "unknown input field",
        ),
        (
            "Order | group by id k { rows: count(k) }",
            "unknown input field",
        ),
        (
            "Order | group by id { n: count() * 2 }",
            "aggregate fields must",
        ),
    ] {
        let error = santaql::compile(query, &catalog).expect_err(query);
        assert!(error.to_string().contains(expected), "{query}: {error}");
    }
}

#[test]
fn stats_and_groups_reject_non_scalar_numeric_and_extremum_arguments() {
    let catalog = common::order_catalog();
    for stage in ["stats", "group by id"] {
        for function in ["sum", "avg", "min", "max"] {
            for value in ["customer", "lineItems", "lineItems.qty"] {
                let query = format!("Order | {stage} {{ result: {function}({value}) }}");
                let err = santaql::compile(&query, &catalog).expect_err(&query);
                assert!(
                    err.to_string().contains("invalid aggregate arguments"),
                    "{query}: {err}"
                );
            }
        }
    }
}

#[test]
fn stats_uses_named_aggregate_calls_and_emits_only_the_requested_fields() {
    let catalog = common::order_catalog();
    let plan = santaql::compile(
        "Order [o] | stats { orders: count(), customers: count(o.customer.name) }",
        &catalog,
    )
    .unwrap();
    assert!(plan.to_string().starts_with("Stats "));
    assert_eq!(
        plan.schema
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        ["orders", "customers"]
    );
    for (query, expected) in [
        ("Order | aggregate { n: count() }", "renamed to stats"),
        ("Order | stats { id }", "aggregate fields must"),
        (
            "Order | stats { n: count(), n: count(id) }",
            "duplicate output field",
        ),
        ("Order | stats { n: count() } { id }", "unknown input field"),
        (
            "Order | stats { n: count(), m: sum(n) }",
            "unknown input field",
        ),
    ] {
        let error = santaql::compile(query, &catalog).expect_err(query);
        assert!(error.to_string().contains(expected), "{query}: {error}");
    }
}

#[test]
fn expand_keeps_the_parent_schema_and_adds_one_element() {
    use santaql::plan::{Field, Kind};
    let catalog = common::order_catalog();
    let plan = santaql::compile("Order | expand lineItems as item", &catalog).unwrap();
    let mut expected = catalog["Order"].clone();
    let Kind::List(element) = &expected
        .iter()
        .find(|f| f.name == "lineItems")
        .unwrap()
        .ty
        .kind
    else {
        panic!("expected a List");
    };
    expected.push(Field::new("item", (**element).clone()));
    assert_eq!(plan.schema, expected);
    assert!(plan.to_string().starts_with("Expand "));
    let old = santaql::compile("Order | unnest lineItems as item", &catalog).unwrap_err();
    assert!(old.to_string().contains("renamed to expand"));
}

#[test]
fn collect_preserves_nullable_elements_and_accepts_exactly_one_argument() {
    use santaql::plan::{Kind, Type};
    let catalog = common::order_catalog();
    let packed = "Order | expand lineItems as i | stats { codes: collect(i.sku) }";
    let list = santaql::compile(packed, &catalog).unwrap();
    assert!(!list.to_string().contains("order by"));
    let code = Type::new(Kind::String, true);
    assert_eq!(list.schema[0].ty, Type::list(code.clone(), false));
    let expanded = santaql::compile(
        &format!("{packed} | expand codes as code {{ code }}"),
        &catalog,
    )
    .unwrap();
    assert_eq!(expanded.schema[0].ty, code);

    for (query, expected) in [
        (
            "Order | stats { ids: collect() }",
            "collect requires exactly one value",
        ),
        (
            "Order | stats { ids: collect(id, id) }",
            "collect requires exactly one value",
        ),
        (
            "Order | group by id { xs: collect(id, id, id) }",
            "collect requires exactly one value",
        ),
        ("Order { ids: collect(id) }", "unknown relation"),
        ("Order | expand customer as c", "expand requires a List"),
        ("Order | expand lineItems as id", "duplicate output field"),
        ("Order | filter lineItems", "expected a Boolean"),
    ] {
        let error = santaql::compile(query, &catalog).expect_err(query);
        assert!(error.to_string().contains(expected), "{query}: {error}");
    }
}

#[test]
fn indexing_is_nullable_and_collect_builds_a_list_of_records() {
    use santaql::plan::{Kind, Type};
    let plan = santaql::compile(
        "Order [o] { value: [1,2][0], rows: collect(Order | filter id == o.id { id }),
            first: collect(Order { id })[0], ids: collect(Order { id }).id }",
        &common::order_catalog(),
    )
    .unwrap();
    assert_eq!(plan.schema[0].ty, Type::new(Kind::Integer, true));
    let Kind::List(element) = &plan.schema[1].ty.kind else {
        panic!("expected a List")
    };
    assert!(!plan.schema[1].ty.nullable && !element.nullable);
    assert!(matches!(element.kind, Kind::Object(_)));
    assert_eq!(plan.schema[2].ty, (**element).clone().optional());
    assert_eq!(
        plan.schema[3].ty,
        Type::list(Type::new(Kind::String, true), false)
    );
}

#[test]
fn invalid_indices_and_unbound_nested_queries_fail_before_execution() {
    let catalog = common::order_catalog();
    for (query, expected) in [
        ("Order[0]", "cannot index a Bag"),
        ("Order { x: id[0] }", "indexing requires a List"),
        ("Order { x: customer[0] }", "indexing requires a List"),
        ("Order { x: lineItems[-1] }", "nonnegative integer"),
        ("Order { x: lineItems[1.5] }", "nonnegative integer"),
        ("Order { x: lineItems[i] }", "nonnegative integer"),
        (
            "Order { x: lineItems[9223372036854775808] }",
            "64-bit range",
        ),
        ("Order { x: lineItems as [0] { sku } }", "identifier"),
        ("Order { x: lineItems[0].missing }", "cannot resolve field"),
        (
            "Order { x: collect(Order { id })[0].customer }",
            "cannot resolve field",
        ),
        ("Order [o] { x: collect(Order [o] { id }) }", "conflicts"),
        (
            "Order { x: collect(Order [i] { id }), y: i.id }",
            "unknown input",
        ),
        (
            "Order { x: collect(Order { id } as Inner Inner) }",
            "expected",
        ),
        ("Order { x: collect(lineItems) }", "unknown relation"),
    ] {
        let err = santaql::compile(query, &catalog).expect_err(query);
        assert!(err.to_string().contains(expected), "{query}: {err}");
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

#[test]
fn hash_comments_run_to_the_end_of_the_line() {
    let catalog = common::order_catalog();
    let plain = santaql::compile(
        "Order | filter id == '# 1' { id, n: 7 // 2, m: 5--1 }",
        &catalog,
    );
    let commented = santaql::compile(
        "# Orders | nothing here\r\nOrder # source\n| filter id == '# 1' # it's { unbalanced\n{ id, # key\n n: 7 // 2, m: 5--1 } # end",
        &catalog,
    );
    assert_eq!(plain.unwrap().to_string(), commented.unwrap().to_string());
    assert!(santaql::compile("# only a comment", &catalog).is_err());
}

#[test]
fn syntax_errors_name_the_line_and_column_and_suggest_a_fix() {
    let catalog = common::order_catalog();
    for (query, expected) in [
        (
            "Order | filter id = 1",
            "unexpected character '=' at line 1, column 19. Use == to compare",
        ),
        (
            "Order\n| filter id == \"é\" & true",
            "unexpected character '&' at line 2, column 20. Use and",
        ),
        ("Order | filter !true", "line 1, column 16. Use not"),
        ("Order\n| filter id == 'a", "token at line 2, column 16"),
        ("Order\r\n  | filtr", "at line 2, column 5"),
        ("Order |\n", "at line 2, column 1"),
        (
            "Order { x: 2e-10 }",
            "cannot have an exponent at line 1, column 12. Use float(\"2e-10\")",
        ),
    ] {
        let error = santaql::compile(query, &catalog)
            .expect_err(query)
            .to_string();
        assert!(error.contains(expected), "{query}: {error}");
    }
}
