// The App Store half of viso-iap: StoreKit 2, which only Swift reaches.
// Each call from Rust names a request; its answer goes back through
// `viso_iap_answer` as a kind and JSON (see `src/wire.rs`), from whichever
// thread StoreKit finishes on. Transactions outside a purchase go through
// `viso_iap_update` once Rust asks for them.

import Foundation
import StoreKit

@_silgen_name("viso_iap_answer")
func visoAnswer(_ request: UInt64, _ kind: Int32, _ text: UnsafePointer<CChar>)

@_silgen_name("viso_iap_update")
func visoUpdate(_ text: UnsafePointer<CChar>)

private let ok: Int32 = 0
private let cancelled: Int32 = 2
private let failed: Int32 = 3
private let denied: Int32 = 4

private func json(_ value: Any) -> String {
    guard let data = try? JSONSerialization.data(withJSONObject: value, options: [.fragmentsAllowed]),
        let text = String(data: data, encoding: .utf8)
    else { return "null" }
    return text
}

private func answer(_ request: UInt64, _ kind: Int32, _ value: Any) {
    let text = kind == ok ? json(value) : (value as? String ?? "")
    text.withCString { visoAnswer(request, kind, $0) }
}

private func fail(_ request: UInt64, _ error: Error) {
    switch error {
    case StoreKitError.userCancelled:
        answer(request, cancelled, "")
    case Product.PurchaseError.purchaseNotAllowed:
        answer(request, denied, "")
    default:
        answer(request, failed, "\(error)")
    }
}

private func strings(_ text: UnsafePointer<CChar>) -> [String] {
    let data = Data(String(cString: text).utf8)
    return (try? JSONSerialization.jsonObject(with: data)) as? [String] ?? []
}

private func millis(_ date: Date) -> Double {
    (date.timeIntervalSince1970 * 1000).rounded()
}

private func micros(_ amount: Decimal) -> Int64 {
    NSDecimalNumber(decimal: amount * 1_000_000).int64Value
}

private func period(_ period: Product.SubscriptionPeriod) -> [String: Any] {
    let unit: String
    switch period.unit {
    case .day: unit = "day"
    case .week: unit = "week"
    case .month: unit = "month"
    case .year: unit = "year"
    @unknown default: unit = "day"
    }
    return ["unit": unit, "count": period.value]
}

private func price(_ amount: Decimal, _ display: String, _ currency: String) -> [String: Any] {
    ["display": display, "micros": micros(amount), "currency": currency]
}

private func offer(
    _ offer: Product.SubscriptionOffer, _ id: String?, _ product: Product, _ currency: String
) -> [String: Any] {
    var phases: [[String: Any]] = []
    switch offer.paymentMode {
    case .payUpFront:
        // One charge for the whole of it.
        phases.append([
            "price": price(offer.price, offer.displayPrice, currency),
            "period": period(offer.period), "cycles": 1,
        ])
    default:
        phases.append([
            "price": price(offer.price, offer.displayPrice, currency),
            "period": period(offer.period), "cycles": offer.periodCount,
        ])
    }
    if let subscription = product.subscription {
        phases.append([
            "price": price(product.price, product.displayPrice, currency),
            "period": period(subscription.subscriptionPeriod), "cycles": 0,
        ])
    }
    return ["id": id ?? NSNull(), "base_plan": NSNull(), "phases": phases]
}

private func encode(_ product: Product) async -> [String: Any] {
    let currency = product.priceFormatStyle.currencyCode
    let kind: String
    switch product.type {
    case .consumable: kind = "consumable"
    case .nonConsumable: kind = "non_consumable"
    case .autoRenewable: kind = "subscription"
    case .nonRenewable: kind = "non_renewing"
    default: kind = "one_time"
    }
    var encoded: [String: Any] = [
        "id": product.id, "kind": kind, "title": product.displayName,
        "description": product.description,
        "price": price(product.price, product.displayPrice, currency),
        "subscription": NSNull(),
    ]
    if let subscription = product.subscription {
        var offers: [[String: Any]] = []
        if let intro = subscription.introductoryOffer, await subscription.isEligibleForIntroOffer {
            offers.append(offer(intro, nil, product, currency))
        }
        for promotional in subscription.promotionalOffers {
            offers.append(offer(promotional, promotional.id, product, currency))
        }
        encoded["subscription"] = [
            "group": subscription.subscriptionGroupID,
            "period": period(subscription.subscriptionPeriod), "offers": offers,
        ]
    }
    return encoded
}

/// The transactions handed to Rust not yet finished, to finish by id.
private actor Kept {
    static let shared = Kept()
    var transactions: [UInt64: Transaction] = [:]

    func keep(_ transaction: Transaction) { transactions[transaction.id] = transaction }

    func take(_ id: UInt64) -> Transaction? { transactions.removeValue(forKey: id) }
}

private func encode(_ result: VerificationResult<Transaction>, finished: Bool) -> [String: Any] {
    let transaction = result.unsafePayloadValue
    var verified = true
    if case .unverified = result { verified = false }
    return [
        "id": String(transaction.id), "original_id": String(transaction.originalID),
        "product": transaction.productID, "quantity": transaction.purchasedQuantity,
        "purchased_at": millis(transaction.purchaseDate),
        "expires_at": transaction.expirationDate.map(millis) ?? NSNull(),
        "revoked_at": transaction.revocationDate.map(millis) ?? NSNull(),
        "pending": false, "finished": finished, "auto_renewing": NSNull(),
        "account": transaction.appAccountToken?.uuidString ?? NSNull(),
        "store": "app_store", "jws": result.jwsRepresentation, "verified": verified,
    ]
}

/// The ids of the transactions not finished yet.
private func unfinished() async -> Set<UInt64> {
    var ids = Set<UInt64>()
    for await result in Transaction.unfinished {
        let transaction = result.unsafePayloadValue
        ids.insert(transaction.id)
        await Kept.shared.keep(transaction)
    }
    return ids
}

private func entitlements() async -> [[String: Any]] {
    let open = await unfinished()
    var owned: [[String: Any]] = []
    for await result in Transaction.currentEntitlements {
        let transaction = result.unsafePayloadValue
        owned.append(encode(result, finished: !open.contains(transaction.id)))
    }
    return owned
}

@_cdecl("viso_iap_products")
public func products(_ request: UInt64, _ ids: UnsafePointer<CChar>) {
    let ids = strings(ids)
    Task {
        do {
            let found = try await Product.products(for: ids)
            var encoded: [[String: Any]] = []
            // In the order asked.
            for id in ids {
                if let product = found.first(where: { $0.id == id }) {
                    encoded.append(await encode(product))
                }
            }
            answer(request, ok, encoded)
        } catch {
            fail(request, error)
        }
    }
}

@_cdecl("viso_iap_purchase")
public func purchase(
    _ request: UInt64, _ id: UnsafePointer<CChar>, _ account: UnsafePointer<CChar>?
) {
    let id = String(cString: id)
    let account = account.map { String(cString: $0) }
    Task {
        do {
            guard AppStore.canMakePayments else {
                answer(request, denied, "")
                return
            }
            guard let product = try await Product.products(for: [id]).first else {
                answer(request, failed, "the App Store sells no `\(id)` to this user")
                return
            }
            var options: Set<Product.PurchaseOption> = []
            if let account {
                guard let token = UUID(uuidString: account) else {
                    answer(request, failed, "the App Store takes an account as a UUID, not `\(account)`")
                    return
                }
                options.insert(.appAccountToken(token))
            }
            switch try await product.purchase(options: options) {
            case .success(let result):
                await Kept.shared.keep(result.unsafePayloadValue)
                answer(request, ok, ["transaction": encode(result, finished: false)])
            case .pending:
                answer(request, ok, ["pending": true])
            case .userCancelled:
                answer(request, cancelled, "")
            @unknown default:
                answer(request, failed, "the App Store answered a purchase it is not known to")
            }
        } catch {
            fail(request, error)
        }
    }
}

@_cdecl("viso_iap_finish")
public func finish(_ request: UInt64, _ id: UnsafePointer<CChar>) {
    let id = UInt64(String(cString: id)) ?? 0
    Task {
        var transaction = await Kept.shared.take(id)
        if transaction == nil {
            for await result in Transaction.unfinished where result.unsafePayloadValue.id == id {
                transaction = result.unsafePayloadValue
            }
        }
        // One not found is finished already.
        await transaction?.finish()
        answer(request, ok, NSNull())
    }
}

private let listening = NSLock()
nonisolated(unsafe) private var listened = false

/// The transactions handed over so far, each with when it was revoked, so
/// one both unfinished and in the updates goes once and a revocation goes
/// again.
private actor Handed {
    var seen = Set<String>()

    func first(_ transaction: Transaction) -> Bool {
        let revoked = transaction.revocationDate.map(millis) ?? 0
        return seen.insert("\(transaction.id) \(revoked)").inserted
    }
}

private func hand(_ result: VerificationResult<Transaction>, _ handed: Handed) async {
    let transaction = result.unsafePayloadValue
    guard await handed.first(transaction) else { return }
    await Kept.shared.keep(transaction)
    json(encode(result, finished: false)).withCString { visoUpdate($0) }
}

@_cdecl("viso_iap_listen")
public func listen() {
    listening.lock()
    defer { listening.unlock() }
    if listened { return }
    listened = true
    Task.detached {
        let handed = Handed()
        for await result in Transaction.unfinished {
            await hand(result, handed)
        }
        for await result in Transaction.updates {
            await hand(result, handed)
        }
    }
}

@_cdecl("viso_iap_entitlements")
public func currentEntitlements(_ request: UInt64) {
    Task { answer(request, ok, await entitlements()) }
}

@_cdecl("viso_iap_restore")
public func restore(_ request: UInt64) {
    Task {
        do {
            try await AppStore.sync()
            answer(request, ok, await entitlements())
        } catch {
            fail(request, error)
        }
    }
}

@_cdecl("viso_iap_subscriptions")
public func subscriptions(_ request: UInt64, _ ids: UnsafePointer<CChar>) {
    let ids = strings(ids)
    Task {
        do {
            let products = try await Product.products(for: ids)
            var groups: [String] = []
            for product in products {
                if let group = product.subscription?.subscriptionGroupID, !groups.contains(group) {
                    groups.append(group)
                }
            }
            let open = await unfinished()
            var encoded: [[String: Any]] = []
            for group in groups {
                for status in try await Product.SubscriptionInfo.status(for: group) {
                    let state: String
                    switch status.state {
                    case .subscribed: state = "active"
                    case .inGracePeriod: state = "grace_period"
                    case .inBillingRetryPeriod: state = "billing_retry"
                    case .revoked: state = "revoked"
                    default: state = "expired"
                    }
                    let transaction = status.transaction.unsafePayloadValue
                    encoded.append([
                        "product": transaction.productID, "state": state,
                        "will_renew": status.renewalInfo.unsafePayloadValue.willAutoRenew,
                        "expires_at": transaction.expirationDate.map(millis) ?? NSNull(),
                        "transaction": encode(
                            status.transaction, finished: !open.contains(transaction.id)),
                    ])
                }
            }
            answer(request, ok, encoded)
        } catch {
            fail(request, error)
        }
    }
}
