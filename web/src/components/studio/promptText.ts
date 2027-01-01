// Slash commands have a single command token. An absolute path such as /Users/me/app is ordinary input.
export const isSlashCommandText = (text: string) => /^\s*\/[\w:-]+(?:\s|$)/u.test(text);
