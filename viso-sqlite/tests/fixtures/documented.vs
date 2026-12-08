import viso::sqlite::{Row, Value, open, query, insert, text, int}

export component Notes {
    state notes: List<Row> = []
    state said = ""

    task load() -> Result<List<Row>, String> {
        await open("notes.db", [
            "CREATE TABLE note (id INTEGER PRIMARY KEY, title TEXT NOT NULL)",
        ])?
        await query("notes.db", "SELECT id, title FROM note ORDER BY id DESC", [])
    }

    task add(title: String) -> Result<List<Row>, String> {
        await insert("notes.db", "INSERT INTO note (title) VALUES (?)", [Value::text(title)])?
        await query("notes.db", "SELECT id, title FROM note ORDER BY id DESC", [])
    }

    effect begin {
        start load() as loading {
            success (rows) { notes = rows }
            error (why) { said = why }
        }
    }

    view {
        Column {
            for note in notes key "{int(note, 0)}" {
                Text(text(note, 1))
            }
            Button("Add") {
                on click {
                    start add("Note {notes.len() + 1}") as adding {
                        success (rows) { notes = rows }
                        error (why) { said = why }
                    }
                }
            }
            Text(said)
        }
    }
}
