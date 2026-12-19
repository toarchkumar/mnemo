import cjs from './openclaw.js';

export const {
  id,
  name,
  description,
  kind,
  configSchema,
  register,
  createOpenClawPlugin,
  OPENCLAW_PLUGIN_MANIFEST,
  OPENCLAW_CONFIG_SCHEMA,
  redactSecrets,
  sanitizeFrameLabel,
  formatFramedRecall,
  isTrivialPrompt,
  isIncognitoSession,
  isPromptInjection,
  checkProviderReadAuthority,
  isInsideGitCheckout,
  ensureKeyfile,
  resolveDbPath,
} = cjs;

export default cjs.default;
