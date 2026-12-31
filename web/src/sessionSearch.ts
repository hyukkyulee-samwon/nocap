export const searchScopes = {
  overview: ['제목·프로젝트', 'Title & project'],
  title: ['제목', 'Title'],
  project: ['프로젝트', 'Project'],
  user: ['프롬프트', 'Prompt'],
  assistant: ['응답', 'Reply'],
  all: ['전체', 'All'],
} as const;
export type SessionSearchScope = keyof typeof searchScopes;

export function readSearchScope(raw: string | null): SessionSearchScope {
  return raw && Object.hasOwn(searchScopes, raw) ? raw as SessionSearchScope : 'overview';
}

interface SearchFields {
  title: string;
  project?: string | null;
  cwd?: string | null;
  last_user_message?: string | null;
  last_assistant_message?: string | null;
}

// Match the same fields as the daemon while the archive search is in flight.
export function localSearchFields(scope: SessionSearchScope, s: SearchFields) {
  switch (scope) {
    case 'overview': return [s.title, s.project, s.cwd];
    case 'title': return [s.title];
    case 'project': return [s.project, s.cwd];
    case 'user': return [s.last_user_message];
    case 'assistant': return [s.last_assistant_message];
    case 'all': return [s.title, s.project, s.cwd, s.last_user_message, s.last_assistant_message];
  }
}
