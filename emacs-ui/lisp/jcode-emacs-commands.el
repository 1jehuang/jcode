;;; jcode-emacs-commands.el --- command surface and keymap -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; The `C-c j' command table: help, clear vs cls, rewind, compact,
;; model selection (`list_models' / `set_model'), image attachments,
;; inline todos and session commands.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'jcode-emacs-protocol)
(require 'jcode-emacs-session)
(require 'jcode-emacs-render)
(require 'jcode-emacs-sessions)
(require 'jcode-emacs-panels)
(require 'jcode-emacs-side-window)

(defun jcode-emacs-commands--error-p (frame)
  "Return non-nil when reply FRAME is an error event."
  (and (hash-table-p frame)
       (equal (gethash "ev" frame) "error")))

(defun jcode-emacs-commands--connection (session)
  "Return SESSION's live connection or signal a user error."
  (let ((conn (and session (jcode-emacs--session-connection session))))
    (unless (jcode-emacs-session--connection-live-p conn)
      (user-error "jcode-emacs: no live connection for session %s"
                  (and session (jcode-emacs--session-id session))))
    conn))

;;; Help

(defvar jcode-emacs-command-map)

(defun jcode-emacs-help ()
  "Display the jcode-emacs command index in `*jcode-emacs-help*'.
Also points at `describe-mode' and `describe-key' for buffer-local help."
  (interactive)
  (let ((buf (get-buffer-create "*jcode-emacs-help*")))
    (with-current-buffer buf
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert "# jcode-emacs help\n\n")
        (insert (format "Prefix: %s\n\n"
                        (or (and (boundp 'jcode-emacs-prefix) jcode-emacs-prefix)
                            "C-c j")))
        (map-keymap
         (lambda (event binding)
           (when (symbolp binding)
             (let* ((key (if (vectorp event)
                             (key-description event)
                           (key-description (vector event))))
                    (doc (and (fboundp binding)
                              (ignore-errors (documentation binding t))))
                    (first-line (and doc
                                     (car (split-string doc "\n")))))
               (insert (format "  %-8s %s%s\n"
                               key binding
                               (if first-line
                                   (concat " — " first-line)
                                 ""))))))
         jcode-emacs-command-map)
        (insert "\nInput buffer: RET send, M-RET/C-j newline, M-p/M-n history.\n")
        (insert "See `describe-mode' and `describe-key' for buffer help.\n"))
      (setq buffer-read-only t))
    (when (called-interactively-p 'any)
      (unless noninteractive
        (pop-to-buffer buf)))
    buf))

;;; Clear vs cls

(defun jcode-emacs-clear (&optional session)
  "Clear the conversation: send `clear' and empty the transcript."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (let ((conn (jcode-emacs-commands--connection session)))
      (jcode-emacs-render-clear-transcript session)
      (jcode-emacs-protocol-request
       conn "clear"
       (list (cons "session_id" (jcode-emacs--session-id session)))
       (lambda (frame)
         (when (jcode-emacs-commands--error-p frame)
           (jcode-emacs-render-insert-status
            session
            (format "clear error: %s" (gethash "message" frame))
            'error)))
       15))))

(defun jcode-emacs-clear-view (&optional session)
  "Clear only the transcript view; send no daemon request."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (jcode-emacs-render-clear-transcript session t)
    nil))

;;; History commands: rewind and compact

(defun jcode-emacs-session-rewind (session message-index)
  "Ask the daemon to rewind SESSION to MESSAGE-INDEX (1-based)."
  (let ((conn (jcode-emacs-commands--connection session)))
    (jcode-emacs-protocol-request
     conn "rewind"
     (list (cons "session_id" (jcode-emacs--session-id session))
           (cons "message_index" message-index))
     (lambda (frame)
       (cond
        ((jcode-emacs-commands--error-p frame)
         (jcode-emacs-render-insert-status
          session
          (format "rewind error: %s" (gethash "message" frame))
          'error))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "ok"))
         (jcode-emacs-sessions-request-history session))))
     15)))

(defun jcode-emacs-rewind (&optional session)
  "Prompt for a transcript message and send `rewind' for it."
  (interactive)
  (let* ((session (or session (jcode-emacs-session-current)))
         (blocks (reverse (jcode-emacs--session-messages session)))
         (index 0)
         (candidates nil))
    (dolist (block blocks)
      (setq index (1+ index))
      (when (memq (jcode-emacs--block-role block) '(user assistant))
        (push (cons (format "%d: %s" index
                            (jcode-emacs-render-block-preview block))
                    index)
              candidates)))
    (setq candidates (nreverse candidates))
    (let* ((choice (if candidates
                       (completing-read "Rewind to: " candidates nil t)
                     (read-number "Message index: " 1)))
           (message-index (if (numberp choice)
                              choice
                            (string-to-number (format "%s" choice)))))
      (when (> message-index 0)
        (jcode-emacs-session-rewind session message-index)))))

(defun jcode-emacs-commands-handle-compacted (session frame)
  "Handle a `compacted' FRAME on SESSION.
Shows the accepted-later notice and re-fetches history."
  (let ((message (and (hash-table-p frame) (gethash "message" frame))))
    (jcode-emacs-render-insert-status
     session
     (if (and (stringp message) (not (string-empty-p message)))
         (format "压缩已接受，稍后生效: %s" message)
       "压缩已接受，稍后生效")
     'system))
  (jcode-emacs-sessions-request-history session))

(defun jcode-emacs-compact (&optional session)
  "Ask the daemon to compact SESSION's transcript asynchronously."
  (interactive)
  (let* ((session (or session (jcode-emacs-session-current)))
         (conn (jcode-emacs-commands--connection session)))
    (jcode-emacs-protocol-request
     conn "compact"
     (list (cons "session_id" (jcode-emacs--session-id session)))
     (lambda (frame)
       (cond
        ((jcode-emacs-commands--error-p frame)
         (jcode-emacs-render-insert-status
          session
          (format "compact error: %s" (gethash "message" frame))
          'error))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "compacted"))
         (jcode-emacs-commands-handle-compacted session frame))))
     15)))

;;; Models

(defun jcode-emacs-commands-list-models (session &optional callback)
  "Send `list_models' for SESSION.
Stores the reply on SESSION and calls CALLBACK with the model list."
  (let ((conn (jcode-emacs-commands--connection session)))
    (jcode-emacs-protocol-request
     conn "list_models"
     (list (cons "session_id" (jcode-emacs--session-id session)))
     (lambda (frame)
       (cond
        ((jcode-emacs-commands--error-p frame)
         (jcode-emacs-render-insert-status
          session
          (format "list_models error: %s" (gethash "message" frame))
          'error))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "models"))
         (jcode-emacs-panels-handle-models session frame)
         (when callback
           (funcall callback (append (gethash "models" frame) nil))))))
     15)))

(defun jcode-emacs-commands-set-model (session model)
  "Send `set_model' for SESSION to MODEL."
  (let ((conn (jcode-emacs-commands--connection session)))
    (jcode-emacs-protocol-request
     conn "set_model"
     (list (cons "session_id" (jcode-emacs--session-id session))
           (cons "model" model))
     (lambda (frame)
       (cond
        ((jcode-emacs-commands--error-p frame)
         (jcode-emacs-render-insert-status
          session
          (format "set_model error: %s" (gethash "message" frame))
          'error))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "model_info"))
         (jcode-emacs-panels-handle-model-info session frame))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "ok"))
         (message "jcode-emacs: model switch requested: %s" model))))
     15)))

(defun jcode-emacs-commands--choose-model (session models current)
  "Prompt for a model from MODELS and switch SESSION to it.
CURRENT is used as the initial completion value."
  (let ((choice (completing-read
                 (format "Model%s: "
                         (if (and (stringp current)
                                  (not (string-empty-p current)))
                             (format " (current %s)" current)
                           ""))
                 models nil t nil nil
                 (and (stringp current) current))))
    (when (and (stringp choice) (not (string-empty-p choice)))
      (jcode-emacs-commands-set-model session choice))))

(defun jcode-emacs-select-model (&optional session)
  "Choose a model from `list_models' and apply it with `set_model'."
  (interactive)
  (let* ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (let ((cached (jcode-emacs--session-models session))
          (current (jcode-emacs--session-models-current session)))
      (if cached
          (jcode-emacs-commands--choose-model session cached current)
        (jcode-emacs-commands-list-models
         session
         (lambda (models)
           (when models
             (jcode-emacs-commands--choose-model session models current))))))))

(defun jcode-emacs-set-model (&optional session model)
  "Set SESSION's model to MODEL, or prompt via `jcode-emacs-select-model'."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (if (and (stringp model) (not (string-empty-p model)))
        (jcode-emacs-commands-set-model session model)
      (jcode-emacs-select-model session))))

;;; Image attachments

(defun jcode-emacs-session-attach-image (session file)
  "Read image FILE into SESSION's pending images as (MIME . BASE64).
Returns the added pair."
  (let* ((path (expand-file-name file))
         (ext (downcase (or (file-name-extension path) "")))
         (mime (pcase ext
                 ("png" "image/png")
                 ("jpg" "image/jpeg")
                 ("jpeg" "image/jpeg")
                 ("gif" "image/gif")
                 ("webp" "image/webp")
                 (_ (user-error "jcode-emacs: unsupported image type: %s"
                                (file-name-nondirectory path))))))
    (unless (file-readable-p path)
      (user-error "jcode-emacs: cannot read image file: %s" path))
    (let* ((bytes (with-temp-buffer
                    (set-buffer-multibyte nil)
                    (insert-file-contents-literally path)
                    (buffer-string)))
           (b64 (base64-encode-string bytes t))
           (pair (cons mime b64)))
      (setf (jcode-emacs--session-pending-images session)
            (append (jcode-emacs--session-pending-images session) (list pair)))
      (message "jcode-emacs: attached image %s (%s)"
               (file-name-nondirectory path) mime)
      pair)))

(defun jcode-emacs-attach-image (file &optional session)
  "Attach image FILE to the current session's next message.
SESSION defaults to the current buffer's session."
  (interactive "fImage file: ")
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (jcode-emacs-session-attach-image session file)))

;;; Todos

(defun jcode-emacs-commands-get-todo-state (session &optional callback)
  "Request `get_todo_state' for SESSION.
Applies the reply to the todo panel and calls CALLBACK with the snapshot."
  (let ((conn (jcode-emacs-commands--connection session)))
    (jcode-emacs-protocol-request
     conn "get_todo_state"
     (list (cons "session_id" (jcode-emacs--session-id session)))
     (lambda (frame)
       (cond
        ((jcode-emacs-commands--error-p frame)
         (jcode-emacs-render-insert-status
          session
          (format "todo error: %s" (gethash "message" frame))
          'error))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "todo_state"))
         (jcode-emacs-panels-handle-todo-state session frame)
         (when callback
           (funcall callback (gethash "state" frame))))))
     15)))

(defun jcode-emacs-todos (&optional session)
  "Show `*jcode-todos*' for SESSION, fetching `get_todo_state' if needed."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (if (jcode-emacs--session-todos session)
        (let ((buf (get-buffer jcode-emacs-panels-todos-buffer-name)))
          (when (and (buffer-live-p buf) (not noninteractive))
            (display-buffer buf))
          buf)
      (jcode-emacs-commands-get-todo-state
       session
       (lambda (_snapshot)
         (let ((buf (get-buffer jcode-emacs-panels-todos-buffer-name)))
           (when (and (buffer-live-p buf) (not noninteractive))
             (display-buffer buf))
           buf))))))

(defun jcode-emacs-insert-todos (&optional session)
  "Insert SESSION's todo snapshot inline in its transcript."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (if (jcode-emacs--session-todos session)
        (jcode-emacs-panels-insert-todos session)
      (jcode-emacs-commands-get-todo-state
       session
       (lambda (_snapshot)
         (jcode-emacs-panels-insert-todos session))))))

(defun jcode-emacs-focus-input (&optional session)
  "Jump to SESSION's input buffer (default: current session).
Creates the input buffer if needed, selects its window interactively,
and places point at the end so the user can type and press RET."
  (interactive)
  (let* ((session (cond
                   ((jcode-emacs--session-p session) session)
                   ((stringp session) (jcode-emacs-session-get session))
                   (t (jcode-emacs-session-current)))))
    (unless session
      (user-error "jcode-emacs: no current session; run M-x jcode-emacs first"))
    (jcode-emacs-sessions--ensure-buffers session)
    (let ((buf (jcode-emacs--session-input-buffer session)))
      (unless (buffer-live-p buf)
        (user-error "jcode-emacs: input buffer is not available"))
      (unless noninteractive
        (pop-to-buffer buf))
      (with-current-buffer buf
        (goto-char (point-max)))
      (unless noninteractive
        (let ((win (get-buffer-window buf)))
          (when (window-live-p win)
            (select-window win))))
      buf)))

;;; Command map

(defvar jcode-emacs-command-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "h") #'jcode-emacs-help)
    (define-key map (kbd "s") #'jcode-emacs-session-picker)
    (define-key map (kbd "n") #'jcode-emacs-new-session)
    (define-key map (kbd "f") #'jcode-emacs-fork-session)
    (define-key map (kbd "t") #'jcode-emacs-transfer-session)
    (define-key map (kbd "a") #'jcode-emacs-archive-session)
    (define-key map (kbd "r") #'jcode-emacs-restore-session)
    (define-key map (kbd "R") #'jcode-emacs-rename-session)
    (define-key map (kbd "c") #'jcode-emacs-clear)
    (define-key map (kbd "l") #'jcode-emacs-clear-view)
    (define-key map (kbd "w") #'jcode-emacs-rewind)
    (define-key map (kbd "p") #'jcode-emacs-compact)
    (define-key map (kbd "m") #'jcode-emacs-select-model)
    (define-key map (kbd "v") #'jcode-emacs-attach-image)
    (define-key map (kbd "o") #'jcode-emacs-todos)
    (define-key map (kbd "I") #'jcode-emacs-insert-todos)
    (define-key map (kbd "e") #'jcode-emacs-focus-input)
    (define-key map (kbd "S") #'jcode-emacs-side-window-toggle)
    (define-key map (kbd "C") #'jcode-emacs-side-window-cycle-source)
    (define-key map (kbd "+") #'jcode-emacs-side-window-resize)
    (define-key map (kbd "T") #'jcode-emacs-side-window-treemacs)
    map)
  "Keymap bound to the `C-c j' prefix.")

;; Bind M2 commands when their module is loaded.
(when (fboundp 'jcode-emacs-cancel)
  (define-key jcode-emacs-command-map (kbd "k") #'jcode-emacs-cancel))
(when (fboundp 'jcode-emacs-soft-interrupt)
  (define-key jcode-emacs-command-map (kbd "i") #'jcode-emacs-soft-interrupt))

(defvar jcode-emacs-mode-map (make-sparse-keymap)
  "Keymap for buffer-local jcode-emacs prefix bindings (ADR-0005).")

(defvar jcode-emacs--installed-prefix nil
  "Prefix currently installed by `jcode-emacs-install-keybindings'.")

(defun jcode-emacs-install-keybindings ()
  "Install `jcode-emacs-prefix' in jcode-emacs mode maps only.
Never modifies `global-map', so user global bindings are preserved.
Set `jcode-emacs-prefix' to nil/empty to skip installation."
  (let ((maps (delq nil (list jcode-emacs-mode-map
                             (and (boundp 'jcode-chat-mode-map)
                                  jcode-chat-mode-map)
                             (and (boundp 'jcode-emacs-input-mode-map)
                                  jcode-emacs-input-mode-map))))
        (prefix (and (boundp 'jcode-emacs-prefix) jcode-emacs-prefix)))
    (when (and (stringp jcode-emacs--installed-prefix)
               (not (string-empty-p jcode-emacs--installed-prefix)))
      (dolist (map maps)
        (define-key map (kbd jcode-emacs--installed-prefix) nil)))
    (setq jcode-emacs--installed-prefix nil)
    (when (and (stringp prefix) (not (string-empty-p prefix)))
      (dolist (map maps)
        (define-key map (kbd prefix) jcode-emacs-command-map))
      (when (boundp 'jcode-chat-mode-map)
        (define-key jcode-chat-mode-map
          (kbd (concat prefix " TAB"))
          #'jcode-emacs-chat-toggle-fold))
      (setq jcode-emacs--installed-prefix prefix))))

(jcode-emacs-install-keybindings)

(provide 'jcode-emacs-commands)

;;; jcode-emacs-commands.el ends here
