import { createPortal } from "react-dom";
import React, { useEffect, useRef } from "react";
import { X } from "lucide-react";

interface ModalProps {
  open: boolean;
  title: string;
  onClose: () => void;
  children: React.ReactNode;
}

/**
 * Native <dialog closedby="any"> modal following Modern Web Guidance,
 * with automatic backdrop click-outside fallback for browsers without closedby.
 */
export function Modal({ open, title, onClose, children }: ModalProps) {
  const ref = useRef<HTMLDialogElement>(null);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    if (open && !el.open) {
      el.showModal();
    } else if (!open && el.open) {
      el.close();
    }
  }, [open]);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const handleClose = () => onClose();
    el.addEventListener("close", handleClose);

    let handleClick: ((e: MouseEvent) => void) | null = null;
    if (!("closedBy" in HTMLDialogElement.prototype)) {
      handleClick = (e: MouseEvent) => {
        if (e.target !== el) return;
        const r = el.getBoundingClientRect();
        if (e.clientY >= r.top && e.clientY <= r.bottom && e.clientX >= r.left && e.clientX <= r.right) return;
        el.close();
      };
      el.addEventListener("click", handleClick);
    }
    return () => {
      el.removeEventListener("close", handleClose);
      if (handleClick) el.removeEventListener("click", handleClick);
    };
  }, [onClose]);

  return (
    <dialog ref={ref} className="modal" {...({ closedby: "any" } as any)} aria-label={title}>
      <div className="modal-head">
        <h2>{title}</h2>
        <button type="button" className="btn sm icon-only" onClick={() => ref.current?.close()} aria-label="关闭">
          <X size={16} />
        </button>
      </div>
      {children}
    </dialog>
  );
}

// showModal() creates a browser top layer above every page z-index.
export function Toast({ message }: { message: string }) {
  const [host, setHost] = React.useState<Element>(document.body);
  React.useLayoutEffect(() => {
    const sync = () => {
      const dialogs = document.querySelectorAll("dialog.modal[open]");
      setHost(dialogs[dialogs.length - 1] ?? document.body);
    };
    sync();
    const observer = new MutationObserver(sync);
    observer.observe(document.body, {
      subtree: true, childList: true, attributeFilter: ["open"],
    });
    return () => observer.disconnect();
  }, []);
  return createPortal(<div className="toast" role="status">{message}</div>, host);
}
