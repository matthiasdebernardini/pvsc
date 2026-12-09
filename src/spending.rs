//! The spending log: dollars by week (weeks start on Monday). Groceries are
//! what the trips paid; eat-out is the cost of meals eaten out; cooked is the
//! price of the servings home meals used, leftovers included at what they
//! inherited; binned is the price of the servings thrown away, each
//! `Binning` counted in the week of its date.

use serde_json::{Value as Json, json};

use crate::error::Result;
use crate::kitchen::cents;
use crate::store::Store;

/// Every week with spending between `from` and `to` (both optional,
/// `YYYY-MM-DD`, inclusive), oldest first, and the totals over them.
pub fn log(store: &mut Store, from: Option<&str>, to: Option<&str>) -> Result<Json> {
    let rows = store.rows(
        "CALL {
             MATCH (t:Trip)-[b:BOUGHT]->(:Lot) RETURN t.date AS day, 'groceries' AS kind, b.price AS dollars, t.id AS item
             UNION ALL
             MATCH (m:Meal {status: 'out'}) RETURN m.date AS day, 'eat_out' AS kind, m.cost AS dollars, m.id AS item
             UNION ALL
             MATCH (m:Meal {status: 'eaten'}) RETURN m.date AS day, 'cooked' AS kind, m.cost AS dollars, m.id AS item
             UNION ALL
             MATCH (b:Binning)-[:BINNED]->(l:Lot)
             RETURN b.date AS day, 'binned' AS kind, b.dollars AS dollars, l.id AS item
         }
         WITH day, kind, dollars, item
         WHERE ($from IS NULL OR day >= date($from)) AND ($to IS NULL OR day <= date($to))
         WITH date.truncate('week', day) AS week, kind, dollars, item
         RETURN toString(week) AS week,
                sum(CASE WHEN kind = 'groceries' THEN dollars ELSE 0.0 END) AS groceries,
                sum(CASE WHEN kind = 'eat_out' THEN dollars ELSE 0.0 END) AS eat_out,
                sum(CASE WHEN kind = 'cooked' THEN dollars ELSE 0.0 END) AS cooked,
                sum(CASE WHEN kind = 'binned' THEN dollars ELSE 0.0 END) AS binned,
                count(DISTINCT CASE WHEN kind = 'groceries' THEN item END) AS trips,
                count(CASE WHEN kind = 'eat_out' THEN item END) AS meals_out,
                count(CASE WHEN kind = 'cooked' THEN item END) AS meals_cooked
         ORDER BY week",
        json!({"from": from, "to": to}),
    )?;
    // groceries, eat_out, cooked, binned; spent = groceries + eat_out.
    const MONEY: [&str; 4] = ["groceries", "eat_out", "cooked", "binned"];
    let mut sums = [0.0; 4];
    let mut weeks: Vec<Json> = Vec::new();
    for mut row in rows {
        let v: Vec<f64> = MONEY
            .iter()
            .map(|k| row[*k].as_f64().unwrap_or(0.0))
            .collect();
        for (n, key) in MONEY.iter().enumerate() {
            sums[n] += v[n];
            row.insert((*key).into(), json!(cents(v[n])));
        }
        row.insert("spent".into(), json!(cents(v[0] + v[1])));
        weeks.push(Json::Object(row));
    }
    let mut totals: serde_json::Map<String, Json> = MONEY
        .iter()
        .zip(sums)
        .map(|(k, v)| ((*k).to_string(), json!(cents(v))))
        .collect();
    totals.insert("spent".into(), json!(cents(sums[0] + sums[1])));
    Ok(json!({
        "from": from, "to": to, "weeks": weeks, "totals": totals,
        "meaning": "spent = groceries + eat_out. cooked is the price of the servings home meals used; binned is the price of the servings thrown away. Weeks start on Monday.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kitchen::{self, NewLot};
    use crate::meals;
    use crate::testing::kitchen_with;

    #[test]
    fn spending_by_week() {
        // Week of 11-30: chicken $2.49 and rice $2.19 on Saturday 12-05.
        let mut store = kitchen_with(&[("chicken thighs", "2026-12-05"), ("rice", "2026-12-05")]);
        meals::ate(
            &mut store,
            &["lot-1".into(), "lot-2".into()],
            "2026-12-05",
            None,
            None,
            None,
        )
        .unwrap();
        meals::ate_out(&mut store, "2026-12-06", Some("lunch"), 12.0).unwrap();
        // Week of 12-07: lettuce $1.99, binned whole; a meal out.
        kitchen::add(
            &mut store,
            NewLot {
                ingredient: "lettuce",
                date: Some("2026-12-07"),
                ..Default::default()
            },
        )
        .unwrap();
        kitchen::bin(&mut store, "lot-3", None, "2026-12-09").unwrap();
        meals::ate_out(&mut store, "2026-12-08", None, 20.25).unwrap();

        let all = log(&mut store, None, None).unwrap();
        let weeks = all["weeks"].as_array().unwrap();
        assert_eq!(weeks.len(), 2);
        assert_eq!(
            weeks[0],
            json!({"week": "2026-11-30", "groceries": 4.68, "eat_out": 12.0, "cooked": 0.94, "binned": 0.0,
                   "spent": 16.68, "trips": 1, "meals_out": 1, "meals_cooked": 1})
        );
        assert_eq!(weeks[1]["week"], "2026-12-07");
        assert_eq!(weeks[1]["binned"], json!(1.99));
        assert_eq!(weeks[1]["spent"], json!(22.24));
        assert_eq!(all["totals"]["spent"], json!(38.92));

        let later = log(&mut store, Some("2026-12-07"), None).unwrap();
        assert_eq!(later["weeks"].as_array().unwrap().len(), 1);
        assert_eq!(later["totals"]["groceries"], json!(1.99));
        assert_eq!(
            log(&mut store, None, Some("2026-11-29")).unwrap()["weeks"],
            json!([])
        );
    }

    #[test]
    fn each_binning_counts_in_its_own_week() {
        // Black beans: 2 servings for $0.89. One binned on Sunday 12-13, one on Monday 12-14.
        let mut store = kitchen_with(&[("black beans", "2026-12-07")]);
        kitchen::bin(&mut store, "lot-1", Some(1.0), "2026-12-13").unwrap();
        kitchen::bin(&mut store, "lot-1", Some(1.0), "2026-12-14").unwrap();
        let weeks = log(&mut store, None, None).unwrap()["weeks"].clone();
        let binned: Vec<(&str, f64)> = weeks
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (w["week"].as_str().unwrap(), w["binned"].as_f64().unwrap()))
            .collect();
        assert_eq!(binned, [("2026-12-07", 0.45), ("2026-12-14", 0.45)]);
    }
}
