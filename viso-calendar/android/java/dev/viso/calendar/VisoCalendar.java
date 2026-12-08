package dev.viso.calendar;

import android.Manifest;
import android.app.Activity;
import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.net.Uri;
import android.os.Handler;
import android.os.HandlerThread;
import android.provider.CalendarContract.Calendars;
import android.provider.CalendarContract.Events;
import android.provider.CalendarContract.Instances;
import android.provider.CalendarContract.Reminders;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.text.ParseException;
import java.text.SimpleDateFormat;
import java.util.ArrayList;
import java.util.Date;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.TimeZone;

import dev.viso.VisoActivity;

/**
 * The Android half of viso-calendar: the calendar provider
 * ({@code CalendarContract}), asked on a thread of the class's, and the calendar
 * runtime permissions, asked of the activity. Each call from Rust names a
 * request and an operation with its JSON (see the crate's {@code src/wire.rs});
 * its answer goes back through {@link #nativeAnswer} as a kind and JSON.
 *
 * <p>Times are milliseconds from the epoch. An event's id is its series' row,
 * the same for each occurrence; an occurrence of a repeating event is told
 * apart by when the series starts it, its "occurrence", and a change made to
 * it alone is the provider's exception row for that time.
 */
public final class VisoCalendar {
    private VisoCalendar() {}

    static native void nativeAnswer(long id, int kind, String text);

    // The kinds of answer.
    private static final int OK = 0;
    private static final int DENIED = 2;
    private static final int FAILED = 3;

    // Where the leave stands.
    private static final int GRANTED = 0;
    private static final int REFUSED = 1;
    private static final int PROMPT = 2;

    private static final String READ = Manifest.permission.READ_CALENDAR;
    private static final String WRITE = Manifest.permission.WRITE_CALENDAR;
    private static final String PREFERENCES = "dev.viso.calendar";
    private static final String ASKED = "asked";
    private static final int REQUEST = 0x5643;

    /** The requests waiting on the user. */
    private static final Set<Long> ASKING = new HashSet<>();

    private static boolean listening;
    private static Handler handler;

    // Permission.

    /** Where the leave stands: the system asks again after one refusal, then no more. */
    static int permission(Context context) {
        if (granted(context)) {
            return GRANTED;
        }
        boolean asked = preferences(context).getBoolean(ASKED, false);
        if (!asked) {
            return PROMPT;
        }
        if (context instanceof Activity) {
            Activity activity = (Activity) context;
            if (activity.shouldShowRequestPermissionRationale(READ)
                    || activity.shouldShowRequestPermissionRationale(WRITE)) {
                return PROMPT;
            }
        }
        return REFUSED;
    }

    /** Asks the user while the leave is undecided, on the activity's thread. */
    static void request(Activity activity, long id) {
        activity.runOnUiThread(() -> {
            int state = permission(activity);
            if (state != PROMPT) {
                nativeAnswer(id, OK, String.valueOf(state));
                return;
            }
            try {
                listen();
            } catch (LinkageError notViso) {
                // An activity that is not the framework's tells no results.
                nativeAnswer(id, FAILED, "the activity is not Viso's");
                return;
            }
            preferences(activity).edit().putBoolean(ASKED, true).apply();
            boolean first;
            synchronized (ASKING) {
                first = ASKING.isEmpty();
                ASKING.add(id);
            }
            // One prompt answers every request made while it is up.
            if (first) {
                activity.requestPermissions(new String[] {READ, WRITE}, REQUEST);
            }
        });
    }

    private static void listen() {
        if (listening) {
            return;
        }
        VisoActivity.addResults(new VisoActivity.Results() {
            @Override
            public void onActivityResult(Activity activity, int request, int result,
                    Intent data) {
            }

            @Override
            public void onRequestPermissionsResult(Activity activity, int request,
                    String[] permissions, int[] grants) {
                if (request != REQUEST) {
                    return;
                }
                Long[] asked;
                synchronized (ASKING) {
                    asked = ASKING.toArray(new Long[0]);
                    ASKING.clear();
                }
                // Interrupted before the user answered, it is still undecided.
                int state = grants.length == 0 ? PROMPT : granted(activity) ? GRANTED : REFUSED;
                for (long id : asked) {
                    nativeAnswer(id, OK, String.valueOf(state));
                }
            }
        });
        listening = true;
    }

    private static boolean granted(Context context) {
        return context.checkSelfPermission(READ) == PackageManager.PERMISSION_GRANTED
                && context.checkSelfPermission(WRITE) == PackageManager.PERMISSION_GRANTED;
    }

    private static SharedPreferences preferences(Context context) {
        return context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE);
    }

    // The provider.

    /** Does {@code op} with the JSON {@code json} on the class's thread, and answers {@code id}. */
    static void call(Context context, long id, String op, String json) {
        handler().post(() -> {
            if (!granted(context)) {
                nativeAnswer(id, DENIED, "");
                return;
            }
            try {
                ContentResolver resolver = context.getContentResolver();
                JSONObject args = new JSONObject(json);
                String answer;
                switch (op) {
                    case "calendars":
                        answer = calendars(resolver).toString();
                        break;
                    case "events":
                        answer = events(resolver, args).toString();
                        break;
                    case "event":
                        answer = event(resolver, args.getLong("id"), optLong(args, "occurrence"))
                                .toString();
                        break;
                    case "save":
                        answer = save(resolver, args).toString();
                        break;
                    case "remove":
                        remove(resolver, args);
                        answer = "null";
                        break;
                    default:
                        nativeAnswer(id, FAILED, "no operation " + op);
                        return;
                }
                nativeAnswer(id, OK, answer);
            } catch (SecurityException e) {
                nativeAnswer(id, DENIED, "");
            } catch (Exception e) {
                nativeAnswer(id, FAILED, String.valueOf(e.getMessage()));
            }
        });
    }

    private static synchronized Handler handler() {
        if (handler == null) {
            HandlerThread thread = new HandlerThread("viso-calendar");
            thread.start();
            handler = new Handler(thread.getLooper());
        }
        return handler;
    }

    private static JSONArray calendars(ContentResolver resolver) throws JSONException {
        String[] columns = {
            Calendars._ID, Calendars.CALENDAR_DISPLAY_NAME, Calendars.CALENDAR_COLOR,
            Calendars.ACCOUNT_NAME, Calendars.CALENDAR_ACCESS_LEVEL,
        };
        long chosen = defaultCalendar(resolver);
        JSONArray out = new JSONArray();
        try (Cursor c = resolver.query(Calendars.CONTENT_URI, columns, null, null, null)) {
            while (c != null && c.moveToNext()) {
                JSONObject calendar = new JSONObject();
                calendar.put("id", String.valueOf(c.getLong(0)));
                calendar.put("title", c.getString(1));
                calendar.put("color", c.getInt(2));
                calendar.put("account", c.getString(3));
                calendar.put("writable", c.getInt(4) >= Calendars.CAL_ACCESS_CONTRIBUTOR);
                calendar.put("default", c.getLong(0) == chosen);
                out.put(calendar);
            }
        }
        return out;
    }

    /** Where an event goes when it names no calendar: the primary writable one, else the first. */
    private static long defaultCalendar(ContentResolver resolver) {
        String[] columns = {Calendars._ID, Calendars.IS_PRIMARY};
        String writable = Calendars.CALENDAR_ACCESS_LEVEL + " >= " + Calendars.CAL_ACCESS_CONTRIBUTOR
                + " AND " + Calendars.VISIBLE + " = 1";
        long first = -1;
        try (Cursor c = resolver.query(Calendars.CONTENT_URI, columns, writable, null,
                Calendars._ID)) {
            while (c != null && c.moveToNext()) {
                if (c.getInt(1) == 1) {
                    return c.getLong(0);
                }
                if (first < 0) {
                    first = c.getLong(0);
                }
            }
        }
        return first;
    }

    private static final String[] INSTANCE = {
        Instances.EVENT_ID, Instances.BEGIN, Instances.END, Instances.ALL_DAY,
        Instances.EVENT_TIMEZONE, Instances.TITLE, Instances.EVENT_LOCATION, Instances.DESCRIPTION,
        Instances.CALENDAR_ID, Instances.RRULE, Instances.ORIGINAL_ID,
        Instances.ORIGINAL_INSTANCE_TIME,
    };

    private static JSONArray events(ContentResolver resolver, JSONObject args)
            throws JSONException {
        Uri.Builder uri = Instances.CONTENT_URI.buildUpon();
        ContentUris.appendId(uri, args.getLong("from"));
        ContentUris.appendId(uri, args.getLong("to"));
        StringBuilder where = new StringBuilder("(" + Instances.STATUS + " IS NULL OR "
                + Instances.STATUS + " != " + Events.STATUS_CANCELED + ")");
        JSONArray named = args.optJSONArray("calendars");
        List<String> values = new ArrayList<>();
        if (named != null && named.length() > 0) {
            where.append(" AND ").append(Instances.CALENDAR_ID).append(" IN (");
            for (int i = 0; i < named.length(); i++) {
                where.append(i == 0 ? "?" : ",?");
                values.add(named.getString(i));
            }
            where.append(")");
        }
        List<JSONObject> found = new ArrayList<>();
        List<Long> rows = new ArrayList<>();
        try (Cursor c = resolver.query(uri.build(), INSTANCE, where.toString(),
                values.toArray(new String[0]), Instances.BEGIN)) {
            while (c != null && c.moveToNext()) {
                JSONObject event = new JSONObject();
                long row = c.getLong(0);
                boolean exception = !c.isNull(10);
                String rule = c.getString(9);
                event.put("id", String.valueOf(exception ? c.getLong(10) : row));
                event.put("start", c.getLong(1));
                event.put("end", c.getLong(2));
                event.put("allDay", c.getInt(3) == 1);
                event.put("timeZone", c.getString(4));
                event.put("title", c.getString(5));
                event.put("location", c.getString(6));
                event.put("notes", c.getString(7));
                event.put("calendar", String.valueOf(c.getLong(8)));
                if (rule != null && !rule.isEmpty()) {
                    event.put("rule", rule);
                    event.put("occurrence", c.getLong(1));
                } else if (exception) {
                    event.put("occurrence", c.getLong(11));
                }
                found.add(event);
                rows.add(row);
            }
        }
        Map<Long, JSONArray> alarms = alarms(resolver, rows);
        JSONArray out = new JSONArray();
        for (int i = 0; i < found.size(); i++) {
            JSONArray minutes = alarms.get(rows.get(i));
            found.get(i).put("alarms", minutes == null ? new JSONArray() : minutes);
            out.put(found.get(i));
        }
        return out;
    }

    /** The minutes before of each of {@code rows}' alerts, by row. */
    private static Map<Long, JSONArray> alarms(ContentResolver resolver, List<Long> rows) {
        Map<Long, JSONArray> out = new HashMap<>();
        Set<Long> unique = new HashSet<>(rows);
        if (unique.isEmpty()) {
            return out;
        }
        StringBuilder where = new StringBuilder(Reminders.EVENT_ID + " IN (");
        boolean first = true;
        for (long row : unique) {
            where.append(first ? "" : ",").append(row);
            first = false;
        }
        where.append(")");
        String[] columns = {Reminders.EVENT_ID, Reminders.MINUTES};
        try (Cursor c = resolver.query(Reminders.CONTENT_URI, columns, where.toString(), null,
                Reminders.MINUTES)) {
            while (c != null && c.moveToNext()) {
                JSONArray minutes = out.get(c.getLong(0));
                if (minutes == null) {
                    minutes = new JSONArray();
                    out.put(c.getLong(0), minutes);
                }
                // The provider's default is -1.
                minutes.put(Math.max(0, c.getInt(1)));
            }
        }
        return out;
    }

    /** The minutes before of the event row {@code id}'s alerts. */
    private static JSONArray alarms(ContentResolver resolver, long id) {
        List<Long> rows = new ArrayList<>();
        rows.add(id);
        JSONArray minutes = alarms(resolver, rows).get(id);
        return minutes == null ? new JSONArray() : minutes;
    }

    /** A row of the events table, as the provider keeps it. */
    private static final class Row {
        long id;
        long calendar;
        long start;
        long end;
        boolean allDay;
        String timeZone;
        String title;
        String location;
        String notes;
        String rule;
        /** The occurrences left out of the series ({@code [zone;]date,date}), or null. */
        String exdate;
        /** Whether the series is known to its account's server, which its exceptions need. */
        boolean synced;
    }

    private static final String[] EVENT = {
        Events._ID, Events.CALENDAR_ID, Events.DTSTART, Events.DTEND, Events.DURATION,
        Events.ALL_DAY, Events.EVENT_TIMEZONE, Events.TITLE, Events.EVENT_LOCATION,
        Events.DESCRIPTION, Events.RRULE, Events.EXDATE, Events._SYNC_ID,
    };

    private static Row row(ContentResolver resolver, long id) {
        try (Cursor c = resolver.query(ContentUris.withAppendedId(Events.CONTENT_URI, id), EVENT,
                null, null, null)) {
            if (c == null || !c.moveToFirst()) {
                throw new IllegalArgumentException("no such event");
            }
            Row row = new Row();
            row.id = c.getLong(0);
            row.calendar = c.getLong(1);
            row.start = c.getLong(2);
            row.end = c.isNull(3) ? row.start + duration(c.getString(4)) : c.getLong(3);
            row.allDay = c.getInt(5) == 1;
            row.timeZone = c.getString(6);
            row.title = c.getString(7);
            row.location = c.getString(8);
            row.notes = c.getString(9);
            row.rule = c.getString(10);
            if (row.rule != null && row.rule.isEmpty()) {
                row.rule = null;
            }
            row.exdate = c.getString(11);
            row.synced = !c.isNull(12);
            return row;
        }
    }

    /** The exception row of the series {@code id} for its occurrence at {@code occurrence}, or -1. */
    private static long exception(ContentResolver resolver, long id, long occurrence) {
        String where = Events.ORIGINAL_ID + " = ? AND " + Events.ORIGINAL_INSTANCE_TIME + " = ?";
        String[] values = {String.valueOf(id), String.valueOf(occurrence)};
        try (Cursor c = resolver.query(Events.CONTENT_URI, new String[] {Events._ID}, where,
                values, null)) {
            return c != null && c.moveToFirst() ? c.getLong(0) : -1;
        }
    }

    /**
     * The event {@code id} as Rust reads it: for an occurrence of a repeating one, its
     * exception row if it was changed alone, else the series.
     */
    private static JSONObject event(ContentResolver resolver, long id, Long occurrence)
            throws JSONException {
        long row = id;
        if (occurrence != null) {
            long changed = exception(resolver, id, occurrence);
            if (changed >= 0) {
                row = changed;
            }
        }
        JSONObject event = json(resolver, row(resolver, row));
        event.put("id", String.valueOf(id));
        if (occurrence != null) {
            event.put("occurrence", occurrence);
        }
        return event;
    }

    private static JSONObject json(ContentResolver resolver, Row row) throws JSONException {
        JSONObject event = new JSONObject();
        event.put("id", String.valueOf(row.id));
        event.put("calendar", String.valueOf(row.calendar));
        event.put("start", row.start);
        event.put("end", row.end);
        event.put("allDay", row.allDay);
        event.put("timeZone", row.timeZone);
        event.put("title", row.title);
        event.put("location", row.location);
        event.put("notes", row.notes);
        if (row.rule != null) {
            event.put("rule", row.rule);
        }
        event.put("alarms", alarms(resolver, row.id));
        return event;
    }

    /** The columns {@code args} sets, but the rule and the end. */
    private static ContentValues values(JSONObject args) throws JSONException {
        ContentValues values = new ContentValues();
        values.put(Events.TITLE, args.optString("title"));
        values.put(Events.EVENT_LOCATION, args.optString("location"));
        values.put(Events.DESCRIPTION, args.optString("notes"));
        values.put(Events.DTSTART, args.getLong("start"));
        boolean allDay = args.optBoolean("allDay");
        values.put(Events.ALL_DAY, allDay ? 1 : 0);
        String zone = args.isNull("timeZone") ? null : args.optString("timeZone", null);
        values.put(Events.EVENT_TIMEZONE,
                allDay ? "UTC" : zone != null ? zone : TimeZone.getDefault().getID());
        String calendar = args.optString("calendar");
        if (!calendar.isEmpty()) {
            values.put(Events.CALENDAR_ID, Long.parseLong(calendar));
        }
        return values;
    }

    /** Sets {@code values}' end: a repeating event's as its duration, a single one's as its end. */
    private static void end(ContentValues values, String rule, long start, long end,
            boolean allDay) {
        if (rule != null) {
            values.put(Events.RRULE, rule);
            values.putNull(Events.DTEND);
            values.put(Events.DURATION, length(start, end, allDay));
        } else {
            values.putNull(Events.RRULE);
            values.putNull(Events.DURATION);
            values.put(Events.DTEND, end);
        }
    }

    /** The span from {@code start} to {@code end} as an RFC 5545 duration, in days when all day. */
    private static String length(long start, long end, boolean allDay) {
        long length = Math.max(0, end - start);
        return allDay ? "P" + Math.max(1, length / 86_400_000L) + "D" : "P" + length / 1000 + "S";
    }

    private static JSONObject save(ContentResolver resolver, JSONObject args)
            throws JSONException {
        String rule = args.isNull("rule") ? null : args.getString("rule");
        boolean setRule = args.optBoolean("setRule");
        boolean setAlarms = args.optBoolean("setAlarms");
        boolean future = args.optBoolean("future");
        long start = args.getLong("start");
        long end = args.getLong("end");
        boolean allDay = args.optBoolean("allDay");
        JSONArray alarms = args.optJSONArray("alarms");
        ContentValues values = values(args);
        String id = args.optString("id");
        if (id.isEmpty()) {
            if (!values.containsKey(Events.CALENDAR_ID)) {
                long calendar = defaultCalendar(resolver);
                if (calendar < 0) {
                    throw new IllegalStateException("no calendar to add the event to");
                }
                values.put(Events.CALENDAR_ID, calendar);
            }
            end(values, rule, start, end, allDay);
            long added = ContentUris.parseId(resolver.insert(Events.CONTENT_URI, values));
            setAlarms(resolver, added, alarms);
            return json(resolver, row(resolver, added));
        }
        long series = Long.parseLong(id);
        Row row = row(resolver, series);
        Long occurrence = row.rule == null ? null : optLong(args, "occurrence");
        String kept = setRule ? rule : row.rule;
        if (occurrence == null || (future && occurrence <= row.start)) {
            // The event, or its whole series.
            end(values, kept, start, end, allDay);
            update(resolver, series, values);
            if (setAlarms) {
                setAlarms(resolver, series, alarms);
            }
            return json(resolver, row(resolver, series));
        }
        if (!future && !row.synced) {
            // The occurrence alone, of a series the provider cannot keep exceptions to: it
            // leaves the series and becomes an event of its own.
            exclude(resolver, row, occurrence);
            if (!values.containsKey(Events.CALENDAR_ID)) {
                values.put(Events.CALENDAR_ID, row.calendar);
            }
            end(values, null, start, end, allDay);
            long added = ContentUris.parseId(resolver.insert(Events.CONTENT_URI, values));
            setAlarms(resolver, added, setAlarms ? alarms : alarms(resolver, row.id));
            return json(resolver, row(resolver, added));
        }
        if (!future) {
            // The occurrence alone, as the series' exception, kept in its calendar.
            values.remove(Events.CALENDAR_ID);
            long changed = exception(resolver, series, occurrence);
            if (changed >= 0) {
                values.put(Events.DTEND, end);
                update(resolver, changed, values);
            } else {
                // A new exception takes no end: the provider adds its duration to the start.
                values.put(Events.DURATION, length(start, end, allDay));
                values.put(Events.ORIGINAL_INSTANCE_TIME, occurrence);
                Uri exceptions =
                        Uri.withAppendedPath(Events.CONTENT_EXCEPTION_URI, String.valueOf(series));
                changed = ContentUris.parseId(resolver.insert(exceptions, values));
            }
            if (setAlarms) {
                setAlarms(resolver, changed, alarms);
            }
            JSONObject event = json(resolver, row(resolver, changed));
            event.put("id", String.valueOf(series));
            event.put("occurrence", occurrence);
            event.remove("rule");
            return event;
        }
        // From a later occurrence on: the series ends before it and another starts.
        int before = count(resolver, row, occurrence);
        endBefore(resolver, row, occurrence);
        if (!values.containsKey(Events.CALENDAR_ID)) {
            values.put(Events.CALENDAR_ID, row.calendar);
        }
        String rest = setRule ? rule : withCount(row.rule, before);
        end(values, rest, start, end, allDay);
        long added = ContentUris.parseId(resolver.insert(Events.CONTENT_URI, values));
        setAlarms(resolver, added, setAlarms ? alarms : alarms(resolver, series));
        return json(resolver, row(resolver, added));
    }

    private static void remove(ContentResolver resolver, JSONObject args) throws JSONException {
        long series = Long.parseLong(args.getString("id"));
        Row row = row(resolver, series);
        Long occurrence = row.rule == null ? null : optLong(args, "occurrence");
        boolean future = args.optBoolean("future");
        if (occurrence == null || (future && occurrence <= row.start)) {
            resolver.delete(ContentUris.withAppendedId(Events.CONTENT_URI, series), null, null);
        } else if (future) {
            endBefore(resolver, row, occurrence);
        } else if (!row.synced) {
            exclude(resolver, row, occurrence);
        } else {
            ContentValues cancelled = new ContentValues();
            cancelled.put(Events.STATUS, Events.STATUS_CANCELED);
            long changed = exception(resolver, series, occurrence);
            if (changed >= 0) {
                update(resolver, changed, cancelled);
            } else {
                cancelled.put(Events.ORIGINAL_INSTANCE_TIME, occurrence);
                resolver.insert(
                        Uri.withAppendedPath(Events.CONTENT_EXCEPTION_URI, String.valueOf(series)),
                        cancelled);
            }
        }
    }

    private static void update(ContentResolver resolver, long id, ContentValues values) {
        resolver.update(ContentUris.withAppendedId(Events.CONTENT_URI, id), values, null, null);
    }

    /**
     * The series {@code row}'s start and rule, as an update that changes when it takes place
     * passes them: the provider expands its occurrences again only for an update that names
     * them.
     */
    private static ContentValues timing(Row row) {
        ContentValues values = new ContentValues();
        values.put(Events.DTSTART, row.start);
        values.put(Events.RRULE, row.rule);
        return values;
    }

    /**
     * Leaves {@code occurrence} out of the series {@code row} by its EXDATE, its exception row
     * gone first: the provider expands the exceptions of a series that has not been synced as
     * events of their own, and drops the series' other occurrences from its instances when one
     * is added.
     */
    private static void exclude(ContentResolver resolver, Row row, long occurrence) {
        resolver.delete(Events.CONTENT_URI,
                Events.ORIGINAL_ID + " = ? AND " + Events.ORIGINAL_INSTANCE_TIME + " = ?",
                new String[] {String.valueOf(row.id), String.valueOf(occurrence)});
        SimpleDateFormat stamp = new SimpleDateFormat(
                row.allDay ? "yyyyMMdd" : "yyyyMMdd'T'HHmmss'Z'", Locale.ROOT);
        stamp.setTimeZone(TimeZone.getTimeZone("UTC"));
        String date = stamp.format(new Date(occurrence));
        ContentValues values = timing(row);
        values.put(Events.EXDATE,
                row.exdate == null || row.exdate.isEmpty() ? date : row.exdate + "," + date);
        update(resolver, row.id, values);
    }

    /** The instants an EXDATE ({@code [zone;]date,date}) leaves out. */
    private static List<Long> excluded(String exdate) {
        List<Long> out = new ArrayList<>();
        if (exdate == null || exdate.isEmpty()) {
            return out;
        }
        String zone = "UTC";
        int split = exdate.indexOf(';');
        if (split >= 0) {
            zone = exdate.substring(0, split);
            exdate = exdate.substring(split + 1);
        }
        for (String date : exdate.split(",")) {
            date = date.trim();
            boolean utc = date.endsWith("Z");
            if (utc) {
                date = date.substring(0, date.length() - 1);
            }
            boolean day = date.length() == 8;
            SimpleDateFormat stamp =
                    new SimpleDateFormat(day ? "yyyyMMdd" : "yyyyMMdd'T'HHmmss", Locale.ROOT);
            stamp.setTimeZone(TimeZone.getTimeZone(utc || day ? "UTC" : zone));
            try {
                out.add(stamp.parse(date).getTime());
            } catch (ParseException e) {
                // Not a date this reads; it leaves nothing out of the count.
            }
        }
        return out;
    }

    /** Ends the series {@code row} before {@code occurrence}, its changes from then on gone. */
    private static void endBefore(ContentResolver resolver, Row row, long occurrence) {
        ContentValues values = timing(row);
        values.put(Events.RRULE, withUntil(row.rule, occurrence - 1000));
        update(resolver, row.id, values);
        resolver.delete(Events.CONTENT_URI,
                Events.ORIGINAL_ID + " = ? AND " + Events.ORIGINAL_INSTANCE_TIME + " >= ?",
                new String[] {String.valueOf(row.id), String.valueOf(occurrence)});
    }

    /**
     * The occurrences the series {@code row} has before {@code occurrence}, changed and left
     * out ones too.
     */
    private static int count(ContentResolver resolver, Row row, long occurrence) {
        int count = 0;
        Uri.Builder uri = Instances.CONTENT_URI.buildUpon();
        ContentUris.appendId(uri, row.start);
        ContentUris.appendId(uri, occurrence);
        try (Cursor c = resolver.query(uri.build(), new String[] {Instances.BEGIN},
                Instances.EVENT_ID + " = ? AND " + Instances.BEGIN + " < ?",
                new String[] {String.valueOf(row.id), String.valueOf(occurrence)}, null)) {
            count += c == null ? 0 : c.getCount();
        }
        try (Cursor c = resolver.query(Events.CONTENT_URI, new String[] {Events._ID},
                Events.ORIGINAL_ID + " = ? AND " + Events.ORIGINAL_INSTANCE_TIME + " < ?",
                new String[] {String.valueOf(row.id), String.valueOf(occurrence)}, null)) {
            count += c == null ? 0 : c.getCount();
        }
        for (long left : excluded(row.exdate)) {
            if (left >= row.start && left < occurrence) {
                count++;
            }
        }
        return count;
    }

    /** {@code rule} ending at {@code until}, its count dropped. */
    private static String withUntil(String rule, long until) {
        SimpleDateFormat stamp = new SimpleDateFormat("yyyyMMdd'T'HHmmss'Z'", Locale.ROOT);
        stamp.setTimeZone(TimeZone.getTimeZone("UTC"));
        return without(rule) + ";UNTIL=" + stamp.format(new Date(until));
    }

    /** {@code rule} with {@code before} fewer occurrences, if it counts them. */
    private static String withCount(String rule, int before) {
        for (String part : rule.split(";")) {
            String upper = part.toUpperCase(Locale.ROOT);
            if (upper.startsWith("COUNT=")) {
                int count = Integer.parseInt(part.substring(6).trim());
                return without(rule) + ";COUNT=" + Math.max(1, count - before);
            }
        }
        return rule;
    }

    /** {@code rule} without its end. */
    private static String without(String rule) {
        StringBuilder out = new StringBuilder();
        for (String part : rule.split(";")) {
            String upper = part.toUpperCase(Locale.ROOT);
            if (part.isEmpty() || upper.startsWith("COUNT=") || upper.startsWith("UNTIL=")) {
                continue;
            }
            out.append(out.length() == 0 ? "" : ";").append(part);
        }
        return out.toString();
    }

    /** Replaces the alerts of the event row {@code id} with {@code minutes} before. */
    private static void setAlarms(ContentResolver resolver, long id, JSONArray minutes) {
        resolver.delete(Reminders.CONTENT_URI, Reminders.EVENT_ID + " = ?",
                new String[] {String.valueOf(id)});
        if (minutes == null) {
            return;
        }
        for (int i = 0; i < minutes.length(); i++) {
            ContentValues alarm = new ContentValues();
            alarm.put(Reminders.EVENT_ID, id);
            alarm.put(Reminders.MINUTES, minutes.optInt(i));
            alarm.put(Reminders.METHOD, Reminders.METHOD_ALERT);
            resolver.insert(Reminders.CONTENT_URI, alarm);
        }
    }

    /** An RFC 5545 duration's milliseconds: {@code P3600S}, {@code PT1H30M}, {@code P1D}. */
    static long duration(String text) {
        if (text == null || text.isEmpty()) {
            return 0;
        }
        long sign = 1;
        int at = 0;
        if (text.charAt(at) == '-' || text.charAt(at) == '+') {
            sign = text.charAt(at) == '-' ? -1 : 1;
            at++;
        }
        long total = 0;
        long number = 0;
        for (; at < text.length(); at++) {
            char c = text.charAt(at);
            if (c >= '0' && c <= '9') {
                number = number * 10 + (c - '0');
                continue;
            }
            long unit;
            switch (c) {
                case 'W': unit = 604_800_000L; break;
                case 'D': unit = 86_400_000L; break;
                case 'H': unit = 3_600_000L; break;
                case 'M': unit = 60_000L; break;
                case 'S': unit = 1000L; break;
                default: unit = 0;
            }
            total += number * unit;
            number = 0;
        }
        return sign * total;
    }

    private static Long optLong(JSONObject args, String key) {
        return args.isNull(key) ? null : args.optLong(key);
    }
}
