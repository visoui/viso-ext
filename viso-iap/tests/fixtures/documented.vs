// The shop `viso::iap`'s documentation shows.
import viso::iap::{Product, products, purchase, finish}

export component Shop {
    state items: List<Product> = []
    state said = ""

    task load() -> Result<List<Product>, String> {
        await products(["coins.100", "pro.monthly"])
    }

    task buy(id: String) -> Result<String, String> {
        let bought = await purchase(id, None)
        match bought {
            Ok(p) => match p.transaction {
                // Have the server check `t.proof` before granting it.
                Some(t) => {
                    let finished = await finish(t)
                    match finished {
                        Ok(_) => Ok("bought {t.product}"),
                        Err(why) => Err(why),
                    }
                }
                None => Ok("waiting for approval"),
            },
            Err(why) => Err(why),
        }
    }

    effect begin {
        start load() as loading {
            success (found) { items = found }
            error (why) { said = why }
        }
    }

    view {
        Column {
            for item in items key item.id {
                Button("{item.title} {item.price}") {
                    on click {
                        start buy(item.id) as buying {
                            success (s) { said = s }
                            error (why) { said = why }
                        }
                    }
                }
            }
            Text(said)
        }
    }
}
