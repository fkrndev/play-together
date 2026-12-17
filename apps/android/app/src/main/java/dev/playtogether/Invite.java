package dev.playtogether;

import java.util.regex.Matcher;
import java.util.regex.Pattern;

/**
 * Pulls a host code (or {@code ip:port}) and an optional PIN out of text
 * pasted from a chat — e.g. the desktop launcher's "Salin kode + PIN"
 * output {@code k3h7q2mx / PIN 927813}.
 */
final class Invite {
    final String host;
    /** Null when the text carried no PIN. */
    final String pin;

    private Invite(String host, String pin) {
        this.host = host;
        this.pin = pin;
    }

    private static final Pattern ADDR = Pattern.compile(
            "(?<![\\w.])(\\d{1,3}(?:\\.\\d{1,3}){3}:\\d{2,5})(?!\\w)");
    // Share codes are 8 base32 chars (a-z, 2-7), optionally "pt-" prefixed.
    private static final Pattern CODE = Pattern.compile(
            "(?i)(?<![a-z0-9])(?:pt-)?([a-z2-7]{8})(?![a-z0-9])");
    private static final Pattern PIN = Pattern.compile(
            "(?i)\\bpin\\b\\D{0,4}(\\d{4,8})");

    /** The invite in {@code text}, or null when nothing in it looks like one. */
    static Invite parse(String text) {
        if (text == null) return null;
        String t = text.trim();
        if (t.isEmpty() || t.length() > 400) return null;
        Matcher p = PIN.matcher(t);
        String pin = p.find() ? p.group(1) : null;

        Matcher a = ADDR.matcher(t);
        if (a.find()) return new Invite(a.group(1), pin);

        // A plain 8-letter word is a valid-looking code too ("tersedia"),
        // so in running text insist on a digit or the "pt-" prefix; a short
        // message that is only the code needs neither.
        String lower = t.toLowerCase();
        Matcher c = CODE.matcher(t);
        String fallback = null;
        while (c.find()) {
            String g = c.group(1).toLowerCase();
            if (hasDigit(g) || lower.contains("pt-" + g)) {
                return new Invite(g, pin);
            }
            if (fallback == null && t.length() <= 30) fallback = g;
        }
        return fallback == null ? null : new Invite(fallback, pin);
    }

    private static boolean hasDigit(String s) {
        for (int i = 0; i < s.length(); i++) {
            if (Character.isDigit(s.charAt(i))) return true;
        }
        return false;
    }
}
