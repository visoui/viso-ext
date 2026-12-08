import viso::sqlite::{Row, Value, open, close, execute, execute_many, query, query_one, text, int, real, is_null}

export component Plan {
    state items: List<Row> = []
    state said = ""
    state closed = ""

    task stock() -> Result<String, String> {
        await open("plan.db", ["CREATE TABLE item (name TEXT NOT NULL, price REAL, stock INTEGER)"])?
        let added = await execute_many("plan.db", "INSERT INTO item VALUES (?, ?, ?)", [
            [Value::text("pear"), Value::real(1.5), Value::int(3)],
            [Value::text("fig"), Value::null, Value::int(0)],
        ])?
        let sold = await execute("plan.db", "UPDATE item SET stock = stock - 1 WHERE stock > 0", [])?
        let missing = await query_one("plan.db", "SELECT name FROM item WHERE name = ?", [Value::text("kiwi")])?
        let found = await query_one("plan.db", "SELECT count(*) FROM item WHERE price IS NULL", [])?
        let unpriced = match found {
            Some(row) => int(row, 0)
            None => -1
        }
        let rows = await query("plan.db", "SELECT name, price, stock FROM item ORDER BY name", [])?
        let mut shown = ""
        for row in rows {
            shown = "{shown}{text(row, 0)}:{real(row, 1)}:{int(row, 2)}:{is_null(row, 1)};"
        }
        let none = match missing {
            Some(_) => "kiwi"
            None => "no kiwi"
        }
        Ok("{added} added, {sold} sold, {unpriced} unpriced, {none}, {shown}")
    }

    task after() -> Result<List<Row>, String> {
        await query("plan.db", "SELECT name FROM item", [])
    }

    effect begin {
        start stock() as stocking {
            success (text) {
                said = text
                close("plan.db")
                start after() as reading {
                    success (rows) { items = rows }
                    error (why) { closed = why }
                }
            }
            error (why) { said = why }
        }
    }

    view {
        Column {
            Text(said)
            Text(closed)
        }
    }
}
