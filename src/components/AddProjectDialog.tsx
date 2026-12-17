import type { ProjectView } from '../ipc/projects';
import { AddProjectForm } from './AddProjectForm';
import { ModalDialog } from './ModalDialog';

/** `AddProjectForm` in a modal; Escape closes only this dialog, not a settings page behind it. */
export function AddProjectDialog({ onAdded, onClose, outsideInert = true }: { onAdded: (view: ProjectView) => void; onClose: () => void; outsideInert?: boolean }) {
  return <ModalDialog titleId="add-project-title" onClose={onClose} outsideInert={outsideInert} marker="data-add-project">
    <AddProjectForm onAdded={onAdded} onCancel={onClose}/>
  </ModalDialog>;
}
