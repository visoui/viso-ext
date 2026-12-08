package dev.viso.iap;

import android.app.Activity;
import android.content.Context;
import android.os.Handler;
import android.os.Looper;

import com.android.billingclient.api.AcknowledgePurchaseParams;
import com.android.billingclient.api.BillingClient;
import com.android.billingclient.api.BillingClientStateListener;
import com.android.billingclient.api.BillingFlowParams;
import com.android.billingclient.api.BillingResult;
import com.android.billingclient.api.ConsumeParams;
import com.android.billingclient.api.PendingPurchasesParams;
import com.android.billingclient.api.ProductDetails;
import com.android.billingclient.api.Purchase;
import com.android.billingclient.api.PurchasesUpdatedListener;
import com.android.billingclient.api.QueryProductDetailsParams;
import com.android.billingclient.api.QueryPurchasesParams;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.List;

/**
 * The Google Play half of viso-iap: Play Billing, which the crate's
 * {@code android/maven.txt} brings into the APK. Each call from Rust names a
 * request; its answer goes back through {@link #nativeAnswer} as a kind and
 * JSON (see the crate's {@code src/wire.rs}). Purchases that come outside a
 * purchase Rust awaits go through {@link #nativeUpdate} once Rust asks for
 * them.
 */
public final class VisoIap {
    private VisoIap() {}

    static native void nativeAnswer(long id, int kind, String text);

    static native void nativeUpdate(String text);

    private static final int OK = 0;
    private static final int UNSUPPORTED = 1;
    private static final int CANCELLED = 2;
    private static final int FAILED = 3;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());

    // Touched on the main thread alone.
    private static BillingClient client;
    private static boolean connected;
    private static final List<Runnable> WAITING = new ArrayList<>();
    private static final List<Long> WAITING_IDS = new ArrayList<>();
    /** The request of the purchase flow shown, or 0. */
    private static long purchasing;
    private static boolean listening;

    // Called by Rust, from any thread.

    static void products(Context context, long id, String ids) {
        MAIN.post(() -> connected(context, id, () -> queryDetails(ids, id, (details) -> {
            JSONArray out = new JSONArray();
            for (ProductDetails product : details) {
                out.put(product(product));
            }
            answer(id, OK, out.toString());
        })));
    }

    static void purchase(Context context, long id, String product, String account, String offer) {
        MAIN.post(() -> connected(context, id, () -> {
            JSONArray ids = new JSONArray();
            ids.put(product);
            queryDetails(ids.toString(), id, (details) -> {
                if (details.isEmpty()) {
                    answer(id, FAILED, "Google Play sells no `" + product + "` to this user");
                    return;
                }
                if (!(context instanceof Activity)) {
                    answer(id, FAILED, "no activity is shown to buy over");
                    return;
                }
                ProductDetails found = details.get(0);
                BillingFlowParams.ProductDetailsParams.Builder params =
                        BillingFlowParams.ProductDetailsParams.newBuilder().setProductDetails(found);
                List<ProductDetails.SubscriptionOfferDetails> offers = found.getSubscriptionOfferDetails();
                if (offers != null && !offers.isEmpty()) {
                    params.setOfferToken(pick(offers, offer).getOfferToken());
                }
                List<BillingFlowParams.ProductDetailsParams> list = new ArrayList<>();
                list.add(params.build());
                BillingFlowParams.Builder flow =
                        BillingFlowParams.newBuilder().setProductDetailsParamsList(list);
                if (account != null) {
                    flow.setObfuscatedAccountId(account);
                }
                if (purchasing != 0) {
                    answer(purchasing, CANCELLED, "");
                }
                purchasing = id;
                BillingResult result = client.launchBillingFlow((Activity) context, flow.build());
                if (result.getResponseCode() != BillingClient.BillingResponseCode.OK) {
                    purchasing = 0;
                    fail(id, result);
                }
            });
        }));
    }

    static void finish(Context context, long id, String token, boolean consume) {
        MAIN.post(() -> connected(context, id, () -> {
            if (consume) {
                client.consumeAsync(
                        ConsumeParams.newBuilder().setPurchaseToken(token).build(),
                        (result, consumed) -> done(id, result));
            } else {
                client.acknowledgePurchase(
                        AcknowledgePurchaseParams.newBuilder().setPurchaseToken(token).build(),
                        (result) -> done(id, result));
            }
        }));
    }

    static void entitlements(Context context, long id) {
        MAIN.post(() -> connected(context, id, () -> owned(id, (purchases) -> {
            JSONArray out = new JSONArray();
            for (Purchase purchase : purchases) {
                if (purchase.getPurchaseState() == Purchase.PurchaseState.PURCHASED) {
                    out.put(purchase(purchase));
                }
            }
            answer(id, OK, out.toString());
        })));
    }

    static void subscriptions(Context context, long id, String ids) {
        MAIN.post(() -> connected(context, id, () -> {
            client.queryPurchasesAsync(
                    QueryPurchasesParams.newBuilder().setProductType(BillingClient.ProductType.SUBS).build(),
                    (result, purchases) -> {
                        if (result.getResponseCode() != BillingClient.BillingResponseCode.OK) {
                            fail(id, result);
                            return;
                        }
                        JSONArray wanted = array(ids);
                        JSONArray out = new JSONArray();
                        for (Purchase purchase : purchases) {
                            if (purchase.getPurchaseState() != Purchase.PurchaseState.PURCHASED) {
                                continue;
                            }
                            for (String product : purchase.getProducts()) {
                                if (!contains(wanted, product)) {
                                    continue;
                                }
                                try {
                                    JSONObject status = new JSONObject();
                                    status.put("product", product);
                                    status.put("state", "active");
                                    status.put("will_renew", purchase.isAutoRenewing());
                                    status.put("expires_at", JSONObject.NULL);
                                    status.put("transaction", purchase(purchase));
                                    out.put(status);
                                } catch (JSONException e) {
                                    // A put of a string or a boolean does not throw.
                                }
                            }
                        }
                        answer(id, OK, out.toString());
                    });
        }));
    }

    static void listen(Context context) {
        MAIN.post(() -> {
            if (listening) {
                return;
            }
            listening = true;
            // What completed while the app was closed, or is not finished.
            connected(context, 0, () -> owned(0, (purchases) -> {
                for (Purchase purchase : purchases) {
                    if (!purchase.isAcknowledged()) {
                        update(purchase);
                    }
                }
            }));
        });
    }

    // The client.

    private interface Details {
        void found(List<ProductDetails> details);
    }

    private interface Owned {
        void found(List<Purchase> purchases);
    }

    private static final PurchasesUpdatedListener UPDATED = (result, purchases) -> {
        long id = purchasing;
        purchasing = 0;
        int code = result.getResponseCode();
        if (id != 0 && code != BillingClient.BillingResponseCode.OK) {
            fail(id, result);
            return;
        }
        if (purchases == null) {
            if (id != 0) {
                answer(id, FAILED, "Google Play answered no purchase");
            }
            return;
        }
        for (Purchase purchase : purchases) {
            if (id != 0) {
                JSONObject outcome = new JSONObject();
                try {
                    if (purchase.getPurchaseState() == Purchase.PurchaseState.PENDING) {
                        outcome.put("pending", true);
                    } else {
                        outcome.put("transaction", purchase(purchase));
                    }
                } catch (JSONException e) {
                    // A put of an object or a boolean does not throw.
                }
                answer(id, OK, outcome.toString());
                id = 0;
            } else if (listening) {
                update(purchase);
            }
        }
    };

    /** Runs {@code then} once the client is connected, or fails {@code id}. */
    private static void connected(Context context, long id, Runnable then) {
        if (client == null) {
            client = BillingClient.newBuilder(context.getApplicationContext())
                    .setListener(UPDATED)
                    .enablePendingPurchases(
                            PendingPurchasesParams.newBuilder().enableOneTimeProducts().build())
                    .enableAutoServiceReconnection()
                    .build();
        }
        if (connected) {
            then.run();
            return;
        }
        WAITING.add(then);
        WAITING_IDS.add(id);
        if (WAITING.size() > 1) {
            return;
        }
        client.startConnection(new BillingClientStateListener() {
            @Override
            public void onBillingSetupFinished(BillingResult result) {
                MAIN.post(() -> {
                    List<Runnable> runs = new ArrayList<>(WAITING);
                    List<Long> ids = new ArrayList<>(WAITING_IDS);
                    WAITING.clear();
                    WAITING_IDS.clear();
                    if (result.getResponseCode() == BillingClient.BillingResponseCode.OK) {
                        connected = true;
                        for (Runnable run : runs) {
                            run.run();
                        }
                    } else {
                        for (long waiting : ids) {
                            fail(waiting, result);
                        }
                    }
                });
            }

            @Override
            public void onBillingServiceDisconnected() {
                MAIN.post(() -> connected = false);
            }
        });
    }

    /** The details of {@code ids}, one-time products and subscriptions, in the order asked. */
    private static void queryDetails(String ids, long id, Details then) {
        JSONArray wanted = array(ids);
        List<ProductDetails> found = new ArrayList<>();
        String[] types = {BillingClient.ProductType.INAPP, BillingClient.ProductType.SUBS};
        queryType(wanted, types, 0, found, id, () -> {
            List<ProductDetails> ordered = new ArrayList<>();
            for (int i = 0; i < wanted.length(); i++) {
                String product = wanted.optString(i);
                for (ProductDetails details : found) {
                    if (details.getProductId().equals(product)) {
                        ordered.add(details);
                        break;
                    }
                }
            }
            then.found(ordered);
        });
    }

    private static void queryType(
            JSONArray wanted, String[] types, int at, List<ProductDetails> found, long id, Runnable then) {
        if (at == types.length || wanted.length() == 0) {
            then.run();
            return;
        }
        List<QueryProductDetailsParams.Product> products = new ArrayList<>();
        for (int i = 0; i < wanted.length(); i++) {
            products.add(QueryProductDetailsParams.Product.newBuilder()
                    .setProductId(wanted.optString(i))
                    .setProductType(types[at])
                    .build());
        }
        client.queryProductDetailsAsync(
                QueryProductDetailsParams.newBuilder().setProductList(products).build(),
                (result, details) -> MAIN.post(() -> {
                    if (result.getResponseCode() != BillingClient.BillingResponseCode.OK) {
                        fail(id, result);
                        return;
                    }
                    found.addAll(details.getProductDetailsList());
                    queryType(wanted, types, at + 1, found, id, then);
                }));
    }

    /** What the user owns, one-time products and subscriptions. */
    private static void owned(long id, Owned then) {
        List<Purchase> all = new ArrayList<>();
        client.queryPurchasesAsync(
                QueryPurchasesParams.newBuilder().setProductType(BillingClient.ProductType.INAPP).build(),
                (result, inApp) -> {
                    if (result.getResponseCode() != BillingClient.BillingResponseCode.OK) {
                        fail(id, result);
                        return;
                    }
                    all.addAll(inApp);
                    client.queryPurchasesAsync(
                            QueryPurchasesParams.newBuilder()
                                    .setProductType(BillingClient.ProductType.SUBS)
                                    .build(),
                            (again, subs) -> MAIN.post(() -> {
                                if (again.getResponseCode() != BillingClient.BillingResponseCode.OK) {
                                    fail(id, again);
                                    return;
                                }
                                all.addAll(subs);
                                then.found(all);
                            }));
                });
    }

    /** The offer {@code wanted} names, by its id or its base plan's; else the base plan's own. */
    private static ProductDetails.SubscriptionOfferDetails pick(
            List<ProductDetails.SubscriptionOfferDetails> offers, String wanted) {
        if (wanted != null) {
            for (ProductDetails.SubscriptionOfferDetails offer : offers) {
                if (wanted.equals(offer.getOfferId())) {
                    return offer;
                }
            }
            for (ProductDetails.SubscriptionOfferDetails offer : offers) {
                if (wanted.equals(offer.getBasePlanId()) && offer.getOfferId() == null) {
                    return offer;
                }
            }
        }
        for (ProductDetails.SubscriptionOfferDetails offer : offers) {
            if (offer.getOfferId() == null) {
                return offer;
            }
        }
        return offers.get(0);
    }

    // Answers.

    private static void answer(long id, int kind, String text) {
        if (id != 0) {
            nativeAnswer(id, kind, text);
        }
    }

    private static void done(long id, BillingResult result) {
        if (result.getResponseCode() == BillingClient.BillingResponseCode.OK) {
            answer(id, OK, "null");
        } else {
            fail(id, result);
        }
    }

    private static void fail(long id, BillingResult result) {
        switch (result.getResponseCode()) {
            case BillingClient.BillingResponseCode.USER_CANCELED:
                answer(id, CANCELLED, "");
                break;
            case BillingClient.BillingResponseCode.BILLING_UNAVAILABLE:
            case BillingClient.BillingResponseCode.FEATURE_NOT_SUPPORTED:
                answer(id, UNSUPPORTED, "");
                break;
            default:
                String message = result.getDebugMessage();
                answer(id, FAILED, "Google Play answered " + result.getResponseCode()
                        + (message == null || message.isEmpty() ? "" : ": " + message));
        }
    }

    private static void update(Purchase purchase) {
        nativeUpdate(purchase(purchase).toString());
    }

    // JSON.

    private static JSONArray array(String text) {
        try {
            return new JSONArray(text);
        } catch (JSONException e) {
            return new JSONArray();
        }
    }

    private static boolean contains(JSONArray array, String value) {
        for (int i = 0; i < array.length(); i++) {
            if (value.equals(array.optString(i))) {
                return true;
            }
        }
        return false;
    }

    private static JSONObject price(String display, long micros, String currency) throws JSONException {
        JSONObject price = new JSONObject();
        price.put("display", display);
        price.put("micros", micros);
        price.put("currency", currency);
        return price;
    }

    /** An ISO 8601 period ({@code P1M}, {@code P3D}) as {@code {"unit", "count"}}. */
    private static JSONObject period(String iso) throws JSONException {
        JSONObject period = new JSONObject();
        String unit = "month";
        int count = 1;
        if (iso != null && iso.length() > 2 && iso.charAt(0) == 'P') {
            char last = iso.charAt(iso.length() - 1);
            try {
                count = Integer.parseInt(iso.substring(1, iso.length() - 1));
            } catch (NumberFormatException e) {
                count = 1;
            }
            switch (last) {
                case 'D': unit = "day"; break;
                case 'W': unit = "week"; break;
                case 'Y': unit = "year"; break;
                default: unit = "month";
            }
        }
        period.put("unit", unit);
        period.put("count", count);
        return period;
    }

    private static JSONObject product(ProductDetails details) {
        JSONObject product = new JSONObject();
        try {
            product.put("id", details.getProductId());
            product.put("title", details.getName());
            product.put("description", details.getDescription());
            ProductDetails.OneTimePurchaseOfferDetails once = details.getOneTimePurchaseOfferDetails();
            List<ProductDetails.SubscriptionOfferDetails> offers = details.getSubscriptionOfferDetails();
            if (offers != null && !offers.isEmpty()) {
                product.put("kind", "subscription");
                JSONArray encoded = new JSONArray();
                for (ProductDetails.SubscriptionOfferDetails offer : offers) {
                    JSONObject o = new JSONObject();
                    o.put("id", offer.getOfferId() == null ? JSONObject.NULL : offer.getOfferId());
                    o.put("base_plan", offer.getBasePlanId());
                    JSONArray phases = new JSONArray();
                    for (ProductDetails.PricingPhase phase : offer.getPricingPhases().getPricingPhaseList()) {
                        JSONObject p = new JSONObject();
                        p.put("price", price(phase.getFormattedPrice(), phase.getPriceAmountMicros(),
                                phase.getPriceCurrencyCode()));
                        p.put("period", period(phase.getBillingPeriod()));
                        boolean recurs = phase.getRecurrenceMode()
                                == ProductDetails.RecurrenceMode.INFINITE_RECURRING;
                        p.put("cycles", recurs ? 0 : phase.getBillingCycleCount());
                        phases.put(p);
                    }
                    o.put("phases", phases);
                    encoded.put(o);
                }
                ProductDetails.SubscriptionOfferDetails base = pick(offers, null);
                List<ProductDetails.PricingPhase> phases = base.getPricingPhases().getPricingPhaseList();
                ProductDetails.PricingPhase last = phases.get(phases.size() - 1);
                product.put("price", price(last.getFormattedPrice(), last.getPriceAmountMicros(),
                        last.getPriceCurrencyCode()));
                JSONObject subscription = new JSONObject();
                subscription.put("group", JSONObject.NULL);
                subscription.put("period", period(last.getBillingPeriod()));
                subscription.put("offers", encoded);
                product.put("subscription", subscription);
            } else {
                product.put("kind", "one_time");
                product.put("price", once == null
                        ? price("", 0, "")
                        : price(once.getFormattedPrice(), once.getPriceAmountMicros(),
                                once.getPriceCurrencyCode()));
                product.put("subscription", JSONObject.NULL);
            }
        } catch (JSONException e) {
            // A put of a string, a number or an object does not throw.
        }
        return product;
    }

    private static JSONObject purchase(Purchase purchase) {
        JSONObject transaction = new JSONObject();
        try {
            String order = purchase.getOrderId();
            transaction.put("id", order == null || order.isEmpty() ? purchase.getPurchaseToken() : order);
            transaction.put("original_id", JSONObject.NULL);
            List<String> products = purchase.getProducts();
            transaction.put("product", products.isEmpty() ? "" : products.get(0));
            transaction.put("quantity", purchase.getQuantity());
            transaction.put("purchased_at", purchase.getPurchaseTime());
            transaction.put("expires_at", JSONObject.NULL);
            transaction.put("revoked_at", JSONObject.NULL);
            transaction.put("pending", purchase.getPurchaseState() == Purchase.PurchaseState.PENDING);
            transaction.put("finished", purchase.isAcknowledged());
            transaction.put("auto_renewing", purchase.isAutoRenewing());
            com.android.billingclient.api.AccountIdentifiers account = purchase.getAccountIdentifiers();
            String obfuscated = account == null ? null : account.getObfuscatedAccountId();
            transaction.put("account", obfuscated == null ? JSONObject.NULL : obfuscated);
            transaction.put("store", "google_play");
            transaction.put("token", purchase.getPurchaseToken());
            transaction.put("json", purchase.getOriginalJson());
            transaction.put("signature", purchase.getSignature());
        } catch (JSONException e) {
            // A put of a string, a number or a boolean does not throw.
        }
        return transaction;
    }
}
