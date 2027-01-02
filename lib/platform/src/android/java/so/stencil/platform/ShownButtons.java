package so.stencil.platform;

import java.util.Arrays;
import java.util.HashMap;
import java.util.Map;

/**
 * The buttons of the notification this process posted last under each id, by names no other
 * post's have: a press
 * can arrive after a newer post took the pressed one's place, and must not take that
 * one down.
 */
final class ShownButtons {
    private final Map<String, String[]> buttons = new HashMap<>();

    /**
     * The names of a post's buttons {@code actions}. The app's ids already differ from post to
     * post, but for the one that opens the app, which gets {@code post}, the post's own.
     */
    static String[] named(String[] actions, String post) {
        String[] names = actions.clone();
        for (int i = 0; i < names.length; i++) {
            if (HeadsUp.OPEN.equals(names[i])) {
                names[i] = HeadsUp.OPEN + ":" + post;
            }
        }
        return names;
    }

    /** Whether this process posted a notification {@code id} that it did not take down. */
    boolean knows(String id) {
        return buttons.containsKey(id);
    }

    /** A notification {@code id} with the buttons {@code actions} replaces the one before. */
    void posted(String id, String[] actions) {
        buttons.put(id, actions);
    }

    /** The notification {@code id} is gone. */
    void removed(String id) {
        buttons.remove(id);
    }

    /** Whether the last notification {@code id} is of this process and has the button. */
    boolean has(String id, String action) {
        String[] actions = buttons.get(id);
        return actions != null && Arrays.asList(actions).contains(action);
    }
}
