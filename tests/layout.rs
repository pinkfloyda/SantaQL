mod common;

use santaql::{compile, plan::Plan};

fn bind(query: &str) -> Plan {
    compile(query, &common::order_catalog()).unwrap_or_else(|err| panic!("{err}\n{query}"))
}

// In these fixtures each token is separated by a space. Keep quoted tokens
// containing whitespace in separate tests so their contents never get rewritten.
fn check_breaks(tokens: &str, expected: &Plan) {
    let tokens: Vec<_> = tokens.split_ascii_whitespace().collect();
    let line = tokens.join(" ");
    for (at, _) in line.match_indices(' ') {
        let mut wrapped = line.clone();
        wrapped.replace_range(at..=at, "\n");
        assert_eq!(&bind(&wrapped), expected, "{wrapped}");
    }
    for separator in [" ", "\t", "\n", "\r\n", "\n\n    "] {
        let wrapped = format!("{separator}{}{separator}", tokens.join(separator));
        assert_eq!(&bind(&wrapped), expected, "{wrapped}");
    }
}

#[test]
fn wrapping_the_order_example_preserves_the_hand_built_plan() {
    let expected = common::hand_built_order();
    check_breaks(
        "Order [ o ] { id , customerName : customer . name ,
         lineItems [ li ] { sku , orderedValue : li . price * li . qty ,
         shipmentQuantities : shipments . qty , orderId : o . id , } , }",
        &expected,
    );
    assert_eq!(
        bind(
            "Order[o]{id,customerName:customer.name,lineItems[li]{sku,orderedValue:li.price*li.qty,shipmentQuantities:shipments.qty,orderId:o.id}}"
        ),
        expected
    );
}

#[test]
fn wrapping_between_tokens_preserves_scope_precedence_and_pipeline_boundaries() {
    for (compact, tokens) in [
        (
            r#"Order[o]|filter(o.customer{name}).name=="Ada"{id,lineItems[i]{sku,parent:o.id}}"#,
            r#"Order [ o ] | filter ( o . customer { name } ) . name == "Ada"
               { id , lineItems [ i ] { sku , parent : o . id } }"#,
        ),
        (
            "Order as [o]|filter o.customer is not null as Kept Kept[k]{id,customer c{label:c.name},lineItems[i]{sku,parent:k.id}}",
            "Order as [ o ] | filter o . customer is not null as Kept
             Kept [ k ] { id , customer c { label : c . name } ,
             lineItems [ i ] { sku , parent : k . id } }",
        ),
        (
            "Order{...customer,id,skus:lineItems.sku}{id,name,skus[s]{code:s}}",
            "Order { ... customer , id , skus : lineItems . sku }
             { id , name , skus [ s ] { code : s } }",
        ),
        (
            r#"Order{n:-(3+2)*4//2%3,ok:not id=="O2" or false and true,d:0.25+1.50}"#,
            r#"Order { n : - ( 3 + 2 ) * 4 // 2 % 3 ,
               ok : not id == "O2" or false and true , d : 0.25 + 1.50 }"#,
        ),
        (
            "Order|expand lineItems as i|group by id parent,i.sku as code{units:sum(i.qty),prices:collect(i.price)}|order by units desc,code asc|limit 2",
            "Order | expand lineItems as i | group by id parent , i . sku as code
             { units : sum ( i . qty ) , prices : collect ( i . price ) }
             | order by units desc , code asc | limit 2",
        ),
        (
            "Order|stats{rows:count(),ids:collect(id)}{rows,ids[i]{copy:i}}",
            "Order | stats { rows : count ( ) , ids : collect ( id ) }
             { rows , ids [ i ] { copy : i } }",
        ),
        (
            "Order[l]|left join Order as [r] on l.id==r.id and r.customer is not null{id,other:r.id}",
            "Order [ l ] | left join Order as [ r ] on l . id == r . id
             and r . customer is not null { id , other : r . id }",
        ),
    ] {
        check_breaks(tokens, &bind(compact));
    }
}

#[test]
fn bracket_contents_distinguish_indices_from_aliases_regardless_of_spacing() {
    let indexed = bind("Order{first:lineItems[0]{sku},code:lineItems[0].sku}");
    let mapped = bind("Order{all:lineItems[i]{code:i.sku}}");
    for gap in ["", " ", "\t", "\n", "\r\n    "] {
        assert_eq!(
            bind(&format!(
                "Order {{ first: lineItems{gap}[{gap}0{gap}] {{ sku }}, code: lineItems{gap}[0].sku }}"
            )),
            indexed
        );
        assert_eq!(
            bind(&format!(
                "Order {{ all: lineItems{gap}[{gap}i{gap}] {{ code: i.sku }} }}"
            )),
            mapped
        );
        assert_eq!(
            bind(&format!("Order {{ lineItems{gap}[0] {{ sku }} }}")),
            bind("Order { lineItems: lineItems[0] { sku } }")
        );
        assert_eq!(
            bind(&format!("Order {{ lineItems{gap}[i] {{ sku }} }}")),
            bind("Order { lineItems as [i] { sku } }")
        );
    }
    check_breaks(
        "Order [ o ] { first : collect ( Order | filter id == o . id { id } ) [ 0 ] . id }",
        &bind("Order[o]{first:collect(Order|filter id==o.id{id})[0].id}"),
    );
    assert_eq!(
        bind("Order | stats { ids: ((collect(id))) } { first: ids [0] }"),
        bind("Order | stats { ids: collect(id) } { first: ids[0] }"),
    );
}

#[test]
fn commas_and_aliases_have_distinct_meanings_across_lines() {
    let input = "Order { id, buyer: customer.name }";
    let alias = bind(&format!("{input} | group by id\nbuyer {{ n: count() }}"));
    let pair = bind(&format!("{input} | group by id,\nbuyer {{ n: count() }}"));
    assert_eq!(
        alias,
        bind(&format!("{input} | group by id as buyer {{ n: count() }}"))
    );
    assert_eq!(alias.schema.len(), 2);
    assert_eq!(pair.schema.len(), 3);

    let input = "Order { customer, c: customer }";
    let alias = bind(&format!("{input} {{ customer\nc {{ name }} }}"));
    let pair = bind(&format!("{input} {{ customer,\nc {{ name }} }}"));
    assert_eq!(
        alias,
        bind(&format!("{input} {{ customer as c {{ name }} }}"))
    );
    assert_eq!(alias.schema.len(), 1);
    assert_eq!(pair.schema.len(), 2);
}

#[test]
fn parentheses_preserve_local_values_and_do_not_enable_list_pipelines() {
    let local = "Order { Order: lineItems } as Local";
    let expected = bind(&format!("{local} Local {{ items: Order {{ sku }} }}"));
    for gap in [" ", "\n", "\r\n\t"] {
        let grouped = format!("{local}{gap}Local {{ items: ((Order{gap}{{ sku }})) }}");
        assert_eq!(bind(&grouped), expected);
        for receiver in ["Order", "lineItems", "customer", "id"] {
            let query = format!("Order {{ x: ({receiver}{gap}| filter true) }}");
            compile(&query, &common::order_catalog()).expect_err(&query);
        }
        let collision = format!("{local}{gap}Local {{ x: (Order{gap}| filter true) }}");
        compile(&collision, &common::order_catalog()).expect_err(&collision);
    }
}

#[test]
fn whitespace_cannot_replace_delimiters_or_split_tokens() {
    for template in [
        "Order { id~customer }",
        "Order | filter true~Order { id }",
        "Order | filter true as~Saved",
        "Order { x: id } as Saved~Saved { id }",
        "Order~.lineItems",
        "Order { x: 1 < 2~< 3 }",
        "Order { id,~ , customer }",
        "Order { x: (1 + 2~}",
        "Order { x: 4 /~/ 2 }",
        "Order { x: 1 >~= 0 }",
        "Order { x: 1.~25 }",
        "Order { .~..customer }",
        "Order | group by id,~{ n: count() }",
        "Order | stats { n: count()~m: count(id) }",
    ] {
        for gap in [" ", "\t", "\n", "\r\n", "\n\n  "] {
            let query = template.replace('~', gap);
            compile(&query, &common::order_catalog()).expect_err(&query);
        }
    }
}

#[test]
fn quoted_pipes_braces_spaces_and_keywords_are_data() {
    let compact = r#"Order{`a | b`: "x  |  {y}",`as`: 'it\'s (ok)',`x\`y`: id}"#;
    let multiline = r#"Order {
        `a | b`:
            "x  |  {y}",
        `as`: 'it\'s (ok)',
        `x\`y`: id,
    }"#;
    assert_eq!(bind(compact), bind(multiline));
    for delimiter in ['\'', '"', '`'] {
        for gap in ["\n", "\r\n"] {
            let query = format!("Order {{ label: {delimiter}x{gap}y{delimiter} }}");
            let err = compile(&query, &common::order_catalog()).expect_err(&query);
            assert!(
                err.to_string().contains("unterminated quoted token"),
                "{err}"
            );
        }
    }
}

#[cfg(feature = "duckdb-backend")]
mod execution {
    use std::{
        fs,
        io::Write,
        path::Path,
        process::{Command, Stdio},
    };

    use santaql::duckdb_backend::Database;
    use serde_json::{Value, json};

    #[test]
    fn example_documents_have_identical_plans_on_one_line_and_with_crlf() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
        for (folder, queries) in [
            (
                "data",
                &["order", "group", "stats", "join", "availability", "nested"][..],
            ),
            ("mixed", &["mixed"][..]),
            (
                "travel/airline/data",
                &[
                    "travel/airline/itinerary",
                    "travel/airline/flight-details",
                    "travel/airline/ticket-legs",
                    "travel/airline/cabin-fares",
                    "travel/airline/reconcile",
                ][..],
            ),
            (
                "travel/nycflights/data",
                &["travel/nycflights/route-delays"][..],
            ),
            ("travel/hotels/data", &["travel/hotels/cancellations"][..]),
            (
                "shopify/data",
                &[
                    "shopify/stockouts",
                    "shopify/forecast",
                    "shopify/reconcile",
                    "shopify/trace",
                ][..],
            ),
            (
                "transit/data",
                &[
                    "transit/connections",
                    "transit/disruptions",
                    "transit/reliability",
                ][..],
            ),
        ] {
            let db = Database::open_folder(root.join(folder)).unwrap();
            for name in queries {
                let source = fs::read_to_string(root.join(format!("{name}.santaql"))).unwrap();
                let plan = db.plan(&source).unwrap();
                let lines: Vec<_> = source.lines().map(str::trim).collect();
                for gap in [" ", "\r\n\t"] {
                    let formatted = lines.join(gap);
                    assert_eq!(db.plan(&formatted).unwrap(), plan, "{name}: {formatted}");
                }
            }
        }
    }

    #[test]
    fn without_a_pipe_the_same_spelling_resolves_by_position() {
        let db = Database::open_folder(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/data"))
            .unwrap();
        for gap in [" ", "\n", "\r\n\t"] {
            let projection = format!("Product{gap}{{ sku }}");
            let mut rows = db.run(&projection).unwrap();
            rows.sort_by_cached_key(Value::to_string);
            assert_eq!(
                rows,
                [
                    json!({"sku":"A"}),
                    json!({"sku":"A"}),
                    json!({"sku":"B"}),
                    json!({"sku":"C"})
                ]
            );

            let local = format!("Order {{ id, Product: lineItems }} as Local{gap}Local");
            let nested = format!("{local} {{ id, items: ({projection}) }}");
            let mut rows = db.run(&nested).unwrap();
            rows.sort_by_key(|row| row["id"].as_str().unwrap().to_owned());
            assert_eq!(
                rows,
                [
                    json!({"id":"O1","items":[{"sku":"A"},{"sku":"B"}]}),
                    json!({"id":"O2","items":[]}),
                ]
            );
            let no_field = format!("Order {{ items: ({projection}) }}");
            let err = db.plan(&no_field).expect_err(&no_field);
            assert!(
                err.to_string()
                    .contains("unknown input field or alias \"Product\""),
                "{err}"
            );
        }
    }

    #[test]
    fn inline_and_multiline_stdin_preserve_quoted_content_and_nested_filter_scope() {
        let compact = r#"Order[o]|filter(o.customer{name}).name=="Ada"{id,lineItems[i]{sku,label:o.id+"  |  "+i.sku}}"#;
        let multiline = r#"Order [o]
            | filter (
                o.customer { name }
              ).name == "Ada"
            {
                id,
                lineItems [i] {
                    sku,
                    label: o.id + "  |  " + i.sku,
                },
            }"#;
        let cli = || {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_santaql"));
            cmd.arg("--data")
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/data"));
            cmd
        };
        let inline = cli().args(["--query", compact]).output().unwrap();
        let mut child = cli()
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(multiline.replace('\n', "\r\n").as_bytes())
            .unwrap();
        let piped = child.wait_with_output().unwrap();
        let expected = json!([{"id":"O1","lineItems":[
            {"sku":"A","label":"O1  |  A"},{"sku":"B","label":"O1  |  B"}
        ]}]);
        for out in [inline, piped] {
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&out.stdout).unwrap(),
                expected
            );
        }
    }
}
