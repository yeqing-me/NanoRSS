// Unsaved changes of the settings sections that keep them (General, the public page), for as long as the app is
// open. A section stores a copy of the form it has on screen, so what waits here is exactly what was typed last.
import { createDrafts } from '../model/drafts.ts';
import { withoutFolder, type PublicForm } from '../model/public.ts';
import { withoutProxy, type SettingsForm } from '../model/settings.ts';

export const drafts = $state(createDrafts<{ general: SettingsForm; public: PublicForm; privacy: string[] }>());

/** A folder was deleted: an unsaved public page form no longer ticks it (its id may be handed out again). */
export const pruneFolder = (id: number): void => drafts.revise('public', (f) => withoutFolder(f, id));

/** A proxy was deleted: an unsaved default network that named it goes back to the saved one (`saved`). */
export const pruneProxy = (id: number, saved: string): void => drafts.revise('general', (f) => withoutProxy(f, id, saved));
