/** Moves the focus once React has shown what takes the place of the control that was pressed. */
export function focusLater(target: () => HTMLElement | null | undefined, tries = 10) {
  setTimeout(() => {
    const element = target();
    if (element) element.focus();
    else if (tries > 0) focusLater(target, tries - 1);
  }, 0);
}
