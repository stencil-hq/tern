package so.stencil.platform;

import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/**
 * What a heads-up notification shows of a text: it gives the title and the body one
 * line each, and cuts the rest, beside buttons that answer all of it. The buttons
 * share one line too, which cuts their labels.
 */
final class HeadsUp {
    /** Columns sure to fit the title's line, which the time shares, on a 360 dp wide phone. */
    static final int TITLE = 20;
    /** Columns sure to fit the body's line there. */
    static final int BODY = 23;

    /** The id of a button that does what a tap does: NotificationAction::OPEN (system.rs). */
    static final String OPEN = "open";

    /** The most a phone's notification is taken to be wide, and its sides, in dp. */
    private static final int WIDTH = 360;
    private static final int SIDES = 32;
    /** What a button has around its label, and a column of the label, in dp. */
    private static final int BUTTON = 32;
    private static final int COLUMN = 8;

    /** A non-joiner between two Arabic letters. */
    private static final String SPELLED = "(?<=[\\u0620-\\u06d3])\\u200c(?=[\\u0620-\\u06d3])";
    /** More columns than any line has. */
    private static final int NEVER = 1 << 16;
    /**
     * The first and the last character of each range {@link #known}. The host that sends
     * the answers lists the same.
     */
    private static final String KNOWN =
            // Latin, Greek and Cyrillic; not the soft hyphen, which hides.
            "\u00a1\u00ac\u00ae\u017f\u0218\u021b\u0386\u038a\u038c\u038c\u038e\u03a1\u03a3\u03ce"
            + "\u0400\u045f\u0490\u04ff\u1ea0\u1ef9"
            // Hebrew, Arabic, Devanagari and Thai.
            + "\u05be\u05be\u05d0\u05ea\u060c\u060c\u061b\u061b\u061f\u061f\u0620\u0652"
            + "\u0660\u0669\u066e\u06d3\u06f0\u06f9\u0900\u097f\u0e01\u0e3a\u0e3f\u0e5b"
            // Chinese, Japanese and Korean.
            + "\u3001\u3002\u3008\u3011\u3041\u3096\u30a1\u30fe\u3400\u4dbf\u4e00\u9fff"
            + "\uac00\ud7a3\uff01\uff5e"
            // Dashes, quotes, bullet, ellipsis, euro and minus.
            + "\u2013\u2014\u2018\u201e\u2022\u2022\u2026\u2026\u20ac\u20ac"
            + "\u2212\u2212";
    private HeadsUp() {}

    /**
     * Whether a line of {@code line} columns ({@link #TITLE}, {@link #BODY}) shows all of
     * {@code text}. {@code fontScale} and {@code widthDp} are the device's.
     */
    static boolean shows(String text, int line, float fontScale, int widthDp) {
        float room = Math.min(1f, widthDp / (float) WIDTH) / Math.max(1f, fontScale);
        return text.indexOf('\n') < 0 && columns(text) <= line * room;
    }

    /**
     * Whether a line of buttons shows all of each of its {@code labels}, no two the same: the host that sends the answers offers none
     * that only look the same. A non-joiner between two Arabic letters, as Persian spells,
     * draws nothing and takes no room.
     */
    static boolean labels(Iterable<String> labels, float fontScale, int widthDp) {
        int room = Math.min(WIDTH, widthDp) - SIDES;
        Set<String> drawn = new HashSet<>();
        for (String one : labels) {
            if (!drawn.add(one.replaceAll(SPELLED, ""))) {
                return false;
            }
            // The system cuts the longest first: a longer button takes no more than this one.
            float width = button(one, fontScale);
            float line = 0;
            for (String label : labels) {
                line += Math.min(width, button(label, fontScale));
            }
            if (line > room) {
                return false;
            }
        }
        return true;
    }

    /** The width of a button labelled {@code label} at most, in dp. */
    private static float button(String label, float fontScale) {
        return columns(label.replaceAll(SPELLED, "")) * COLUMN * Math.max(1f, fontScale) + BUTTON;
    }

    /**
     * Whether a notification saying {@code body} offers its buttons {@code labels}: one that
     * asks for the device to be unlocked ({@code unlock}) has consequences, so they show
     * only beside all of the body and where every label is whole, also those of the others:
     * what a cut one does is not said.
     */
    static boolean offers(boolean[] unlock, String[] labels, String body, float fontScale,
            int widthDp) {
        for (boolean consequences : unlock) {
            if (consequences) {
                // The system draws three buttons at most.
                List<String> drawn =
                        Arrays.asList(labels).subList(0, Math.min(3, labels.length));
                return shows(body, BODY, fontScale, widthDp)
                        && labels(drawn, fontScale, widthDp);
            }
        }
        return true;
    }

    /**
     * How many of its buttons, from the first, a notification saying {@code body} under
     * {@code title} has: all it {@link #offers}; else all but a last one that opens the app
     * ({@link #OPEN}), as a tap on the notification does the same; else none. With one that
     * asks for the device to be unlocked ({@code unlock}), all of the title must show too.
     */
    static int count(String[] ids, boolean[] unlock, String[] labels, String title, String body,
            float fontScale, int widthDp) {
        for (boolean consequences : unlock) {
            if (consequences && !shows(title, TITLE, fontScale, widthDp)) {
                return 0;
            }
        }
        int all = ids.length;
        if (offers(unlock, labels, body, fontScale, widthDp)) {
            return all;
        }
        int rest = all - 1;
        return all > 0 && OPEN.equals(ids[rest])
                && offers(Arrays.copyOf(unlock, rest), Arrays.copyOf(labels, rest), body,
                        fontScale, widthDp) ? rest : 0;
    }

    /**
     * The width of {@code text} at most: one column for what is no wider than a digit, two
     * for what is known to be no wider than two, and {@link #NEVER} with any other character,
     * which may be of any width or draw nothing. The host that sends the answers counts the same.
     */
    private static int columns(String text) {
        int columns = 0;
        for (int i = 0; i < text.length(); i++) {
            char c = text.charAt(i);
            boolean narrow = (c >= ' ' && c <= '?' || c >= '[' && c <= '}')
                    && "mw%&+=<>#".indexOf(c) < 0;
            if (!narrow && !(c >= ' ' && c <= '~') && !known(c)) {
                return NEVER;
            }
            columns += narrow ? 1 : 2;
        }
        return columns;
    }

    /** Whether {@code c}, no ASCII, is known to be no wider than two digits. */
    private static boolean known(char c) {
        for (int i = 0; i < KNOWN.length(); i += 2) {
            if (c >= KNOWN.charAt(i) && c <= KNOWN.charAt(i + 1)) {
                return true;
            }
        }
        return false;
    }
}
