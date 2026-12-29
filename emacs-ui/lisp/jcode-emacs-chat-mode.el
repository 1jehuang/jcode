;;; jcode-emacs-chat-mode.el --- read-only transcript major mode -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; `jcode-chat-mode' is the read-only major mode for transcript buffers.
;; It derives from `special-mode', provides a header line, TAB folding
;; for reasoning/other foldable blocks, and imenu entries for user and
;; assistant messages.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'jcode-emacs-session)
(require 'jcode-emacs-render)

(declare-function jcode-emacs-tools-stop-spinner "jcode-emacs-tools" (session))
(declare-function jcode-emacs-session--detach-and-close "jcode-emacs-session" (session))

(defvar-local jcode-emacs--session nil
  "Session struct bound to the current transcript buffer.")

(defvar jcode-chat-mode-map
  (let ((map (make-sparse-keymap)))
    (set-keymap-parent map special-mode-map)
    (define-key map (kbd "TAB") #'jcode-emacs-chat-toggle-fold)
    (define-key map (kbd "C-c j TAB") #'jcode-emacs-chat-toggle-fold)
    map)
  "Keymap for `jcode-chat-mode'.")

(define-derived-mode jcode-chat-mode special-mode "jcode-chat"
  "Major mode for the jcode-emacs transcript buffer.

\\{jcode-chat-mode-map}"
  (setq buffer-read-only t)
  (setq-local jcode-emacs--session nil)
  (setq-local header-line-format
              '(:eval (jcode-emacs-session-header-line jcode-emacs--session)))
  (setq-local imenu-create-index-function #'jcode-emacs-chat-mode--imenu)
  (add-hook 'post-command-hook
            #'jcode-emacs-render-follow-post-command nil t)
  (when (fboundp 'visual-line-mode)
    (visual-line-mode 1)))

(defun jcode-emacs-chat-mode--kill-buffer ()
  "Detach the session and clean up when its transcript buffer is killed.
Sends `detach_session', stops the bridge process, cancels all timers and
removes the session from the registry (without archiving it)."
  (when jcode-emacs--session
    (let ((session jcode-emacs--session)
          (input (jcode-emacs--session-input-buffer jcode-emacs--session)))
      (setf (jcode-emacs--session-buffer session) nil)
      (when (fboundp 'jcode-emacs-session--detach-and-close)
        (jcode-emacs-session--detach-and-close session))
      (when (buffer-live-p input)
        (kill-buffer input)))))

(defun jcode-emacs-chat-mode--short-id (session)
  "Return a short id string for SESSION for use in buffer names."
  (let ((id (jcode-emacs--session-id session)))
    (if (and (stringp id) (> (length id) 8))
        (substring id 0 8)
      (or id "unknown"))))

(defun jcode-emacs-chat-mode--buffer-name (session)
  "Return the canonical transcript buffer name for SESSION.
Format: `*jcode: <display-title> (<short-id>)*' (ADR-0004/ADR-0007)."
  (let* ((title (or (and (fboundp 'jcode-emacs--session-display-title)
                         (jcode-emacs--session-display-title session))
                    "未命名"))
         (clean (string-trim
                 (replace-regexp-in-string "[\n\r\t]+" " " (format "%s" title)))))
    (when (string-empty-p clean) (setq clean "未命名"))
    (format "*jcode: %s (%s)*" clean
            (jcode-emacs-chat-mode--short-id session))))

(defun jcode-emacs-chat-mode--open-buffer (session)
  "Create or reuse and return the transcript buffer for SESSION."
  (let ((existing (jcode-emacs--session-buffer session)))
    (if (and (buffer-live-p existing)
             (with-current-buffer existing
               (eq major-mode 'jcode-chat-mode)))
        (progn
          (with-current-buffer existing
            (setq-local jcode-emacs--session session))
          existing)
      (let* ((name (jcode-emacs-chat-mode--buffer-name session))
             (buffer (get-buffer-create name)))
        (with-current-buffer buffer
          (jcode-chat-mode)
          (setq-local jcode-emacs--session session)
          (add-hook 'kill-buffer-hook #'jcode-emacs-chat-mode--kill-buffer nil t))
        (setf (jcode-emacs--session-buffer session) buffer)
        buffer))))

(defun jcode-emacs-chat-mode--imenu ()
  "Build the imenu index for the current transcript buffer.
Indexes user and assistant message blocks in transcript order."
  (let ((session jcode-emacs--session)
        entries)
    (when session
      (dolist (block (reverse (jcode-emacs--session-messages session)))
        (let ((role (jcode-emacs--block-role block)))
          (when (memq role '(user assistant))
            (push (cons (format "%s: %s"
                                (capitalize (symbol-name role))
                                (jcode-emacs-render-block-preview block))
                        (jcode-emacs-render-block-start block))
                  entries)))))
    (nreverse entries)))

(defun jcode-emacs-chat-toggle-fold ()
  "Toggle the fold at point in a `jcode-chat-mode' buffer."
  (interactive)
  (jcode-emacs-render-toggle-fold-at-point))

(provide 'jcode-emacs-chat-mode)

;;; jcode-emacs-chat-mode.el ends here
