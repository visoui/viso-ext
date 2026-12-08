// A pure `.vs` shop: it lists what the store sells, buys the first product,
// finishes it, shows what the user owns, and each transaction the store
// hands over later.
import viso::iap::{Product, Transaction, products, purchase, finish, entitlements, next_transaction, owns}

export component Shop {
    state listed = "nothing listed"
    state bought = "nothing bought"
    state owned = "nothing owned"
    state later = "nothing later"

    task load() -> Result<List<Product>, String> {
        await products(["coins", "pro"])
    }

    task buy(id: String) -> Result<String, String> {
        let done = await purchase(id, None)
        match done {
            Ok(p) => match p.transaction {
                Some(t) => {
                    let finished = await finish(t)
                    match finished {
                        Ok(_) => Ok("bought {t.product} as {t.id}"),
                        Err(why) => Err(why),
                    }
                }
                None => Ok("pending"),
            },
            Err(why) => Err(why),
        }
    }

    task mine() -> Result<List<Transaction>, String> {
        await entitlements()
    }

    task follow(seen: I64) -> Transaction {
        await next_transaction(seen)
    }

    action watch(seen: I64) {
        start follow(seen) as following {
            success (t) {
                later = "#{t.number} {t.product} {t.store}"
                watch(t.number)
            }
        }
    }

    action check() {
        start mine() as checking {
            success (list) {
                owned = "owns pro {owns(list, "pro")} coins {owns(list, "coins")}"
            }
        }
    }

    effect begin {
        transaction {
            watch(0)
            start load() as loading {
                success (found) {
                    listed = "{found.len()} listed"
                    start buy("pro") as buying {
                        success (s) {
                            bought = s
                            check()
                        }
                        error (why) { bought = "failed: {why}" }
                    }
                }
                error (why) { listed = "failed: {why}" }
            }
        }
    }

    view {
        Column {
            width: 300dp
            height: 100dp
            Text(listed) { width: 300dp; height: 20dp }
            Text(bought) { width: 300dp; height: 20dp }
            Text(owned) { width: 300dp; height: 20dp }
            Text(later) { width: 300dp; height: 20dp }
        }
    }
}
