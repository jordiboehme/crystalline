/**
 * The rule for a new password, as the server checks it
 * (`MIN_PASSWORD_CHARS` in crystalline-identity's auth store).
 *
 * Shown under every field where a password is chosen. The server refuses a
 * shorter one with its own sentence, which the form shows as it shows every
 * other refusal; this text only says the rule before anybody runs into it.
 * A password set before the rule existed keeps signing in, so the sign-in
 * form says nothing about it.
 */
export const MIN_PASSWORD_LENGTH = 12;

/** The hint under a new-password field. */
export const PASSWORD_RULE = `At least ${MIN_PASSWORD_LENGTH} characters.`;
