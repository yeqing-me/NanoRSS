// Subscription drivers offered by the add dialog. Adding a driver starts by adding its option here (and its
// inputs or request in the dialog).
export type Driver = 'feed' | 'github' | 'nodeseek';

/** [id, label] in the order the type picker shows them. */
export const DRIVERS: readonly (readonly [Driver, string])[] = [
  ['feed', 'RSS/Atom'],
  ['github', 'GitHub'],
  ['nodeseek', 'NodeSeek'],
];

const REPO_RE = /^(?:https?:\/\/github\.com\/)?([A-Za-z0-9-]+)\/([A-Za-z0-9._-]+?)(?:\.git)?\/?$/;

/** `owner/repo` when the input is a GitHub repository spelling or URL; null otherwise. */
export function githubRepo(input: string): string | null {
  const match = REPO_RE.exec(input.trim());
  return match ? `${match[1]}/${match[2]}` : null;
}
