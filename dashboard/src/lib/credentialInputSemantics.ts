const CREDENTIAL_TEXT_HYGIENE = {
  autoCapitalize: "none",
  autoCorrect: "off",
  spellCheck: false,
} as const;

export const CURRENT_PASSWORD_INPUT_SEMANTICS = {
  ...CREDENTIAL_TEXT_HYGIENE,
  autoComplete: "current-password",
} as const;

export const NEW_TOKEN_INPUT_SEMANTICS = {
  ...CREDENTIAL_TEXT_HYGIENE,
  autoComplete: "new-password",
  "data-1p-ignore": "true",
} as const;
