use santaql::plan::*;

pub fn order_catalog() -> Catalog {
    let id = Type::new(Kind::String, true);
    let number = Type::new(Kind::Integer, true);
    let shipments = Type::list(
        Type::object(vec![Field::new("qty", number.clone())], true),
        true,
    );
    let items = Type::list(
        Type::object(
            vec![
                Field::new("sku", id.clone()),
                Field::new("price", number.clone()),
                Field::new("qty", number),
                Field::new("shipments", shipments),
            ],
            true,
        ),
        true,
    );
    let customer = Type::object(vec![Field::new("name", id.clone())], true);
    Catalog::from([(
        "Order".into(),
        vec![
            Field::new("id", id),
            Field::new("customer", customer),
            Field::new("lineItems", items),
        ],
    )])
}

fn field(input: &Expr, name: &str) -> Expr {
    let Kind::Object(fields) = &input.ty.kind else {
        panic!("expected object")
    };
    Expr::field(
        input.clone(),
        fields.iter().find(|field| field.name == name).unwrap(),
    )
}

fn element(input: &Expr) -> Type {
    let Kind::List(element) = &input.ty.kind else {
        panic!("expected list")
    };
    (**element).clone()
}

pub fn hand_built_order() -> Plan {
    let schema = order_catalog().remove("Order").unwrap();
    let row = Binding(0);
    let item = Binding(1);
    let shipment = Binding(2);
    let order = Expr::reference(row, Type::object(schema.clone(), false));
    let items = field(&order, "lineItems");
    let line_item = Expr::reference(item, element(&items));
    let shipments = field(&line_item, "shipments");
    let shipment_qty = field(&Expr::reference(shipment, element(&shipments)), "qty");
    let ordered_value = Expr::new(
        Type::new(Kind::Integer, true),
        Expression::Binary(
            Binary::Mul,
            Box::new(field(&line_item, "price")),
            Box::new(field(&line_item, "qty")),
        ),
    );
    let item_result = Expr::object(vec![
        NamedExpr::new("sku", field(&line_item, "sku")),
        NamedExpr::new("orderedValue", ordered_value),
        NamedExpr::new(
            "shipmentQuantities",
            Expr::map(shipments, shipment, shipment_qty),
        ),
        NamedExpr::new("orderId", field(&order, "id")),
    ]);
    Plan::scan("Order", schema).project(
        row,
        vec![
            NamedExpr::new("id", field(&order, "id")),
            NamedExpr::new("customerName", field(&field(&order, "customer"), "name")),
            NamedExpr::new("lineItems", Expr::map(items, item, item_result)),
        ],
    )
}
