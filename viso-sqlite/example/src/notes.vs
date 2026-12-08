// A list of notes in `notes.db`: add one, tap one to tick it, clear the
// ticked ones. The second migration came with the ticks: a database the
// first version made gains the column at its next launch.
import viso::sqlite::{Row, Value, open, query, insert, execute, text, int}

const ALL: String = "SELECT id, title, done FROM note ORDER BY id"

fn label(note: Row) -> String {
    if int(note, 2) == 1 { "{text(note, 1)} (done)" } else { text(note, 1) }
}

export component Notes {
    state notes: List<Row> = []
    state said = "opening"

    task load() -> Result<List<Row>, String> {
        await open("notes.db", [
            "CREATE TABLE note (id INTEGER PRIMARY KEY, title TEXT NOT NULL)",
            "ALTER TABLE note ADD COLUMN done INTEGER NOT NULL DEFAULT 0",
        ])?
        await query("notes.db", ALL, [])
    }

    task add(title: String) -> Result<List<Row>, String> {
        await insert("notes.db", "INSERT INTO note (title) VALUES (?)", [Value::text(title)])?
        await query("notes.db", ALL, [])
    }

    task tick(id: I64) -> Result<List<Row>, String> {
        await execute("notes.db", "UPDATE note SET done = 1 - done WHERE id = ?", [Value::int(id)])?
        await query("notes.db", ALL, [])
    }

    task clear() -> Result<List<Row>, String> {
        await execute("notes.db", "DELETE FROM note WHERE done = 1", [])?
        await query("notes.db", ALL, [])
    }

    effect begin {
        start load() as loading {
            success (rows) { notes = rows; said = "{rows.len()} notes" }
            error (why) { said = why }
        }
    }

    view {
        Column {
            gap: 12dp
            padding: 24dp
            Button("Add note") {
                on click {
                    start add("Note {notes.len() + 1}") as adding {
                        success (rows) { notes = rows; said = "{rows.len()} notes" }
                        error (why) { said = why }
                    }
                }
            }
            for note in notes key "{int(note, 0)}" {
                Button(label(note)) {
                    on click {
                        start tick(int(note, 0)) as ticking {
                            success (rows) { notes = rows }
                            error (why) { said = why }
                        }
                    }
                }
            }
            Button("Clear done") {
                on click {
                    start clear() as clearing {
                        success (rows) { notes = rows; said = "{rows.len()} notes" }
                        error (why) { said = why }
                    }
                }
            }
            Text(said)
        }
    }
}
