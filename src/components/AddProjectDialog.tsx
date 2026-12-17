import { useState } from 'react';
import type { ProjectView } from '../ipc/projects';
import { AddProjectForm } from './AddProjectForm';
import { ModalDialog } from './ModalDialog';

/** `AddProjectForm` in a modal; Escape closes only this dialog, not a settings page behind it, and not while a request runs. */
export function AddProjectDialog({ onAdded, onClose, outsideInert = true }: { onAdded: (view: ProjectView) => void; onClose: () => void; outsideInert?: boolean }) {
  const [busy, setBusy] = useState(false);
  return <ModalDialog titleId="add-project-title" onClose={onClose} canClose={!busy} outsideInert={outsideInert} marker="data-add-project">
    <AddProjectForm onAdded={onAdded} onCancel={onClose} onBusyChange={setBusy}/>
  </ModalDialog>;
}
