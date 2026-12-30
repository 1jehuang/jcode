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
(require 'jcode-emacs-info-windows)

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

(defconst jcode-emacs-models-buffer-name "*jcode-models*"
  "Buffer name for the current model and route availability view.")

(defun jcode-emacs-commands--string (value)
  "Return VALUE as a non-empty string, or nil."
  (cond
   ((stringp value) (and (not (string-empty-p value)) value))
   ((and value (not (eq value :json-false)) (not (eq value :false)))
    (format "%s" value))
   (t nil)))

(defun jcode-emacs-commands--truthy-p (value)
  "Return non-nil when VALUE is a truthy JSON value."
  (and value
       (not (eq value :json-false))
       (not (eq value :false))
       (not (equal value "false"))))

(defun jcode-emacs-commands--routes (session)
  "Return SESSION's runtime routes list, or nil."
  (let ((info (and session (jcode-emacs--session-runtime-info session))))
    (and (hash-table-p info)
         (append (gethash "routes" info) nil))))

(defun jcode-emacs-commands--route-for (session model provider)
  "Find SESSION's route for MODEL and optional PROVIDER."
  (cl-find-if
   (lambda (route)
     (and (hash-table-p route)
          (equal (jcode-emacs-commands--string (gethash "model" route)) model)
          (or (null provider)
              (equal (jcode-emacs-commands--string
                      (gethash "provider" route))
                     provider))))
   (jcode-emacs-commands--routes session)))

(defun jcode-emacs-commands--model-entry (session item)
  "Normalize a models ITEM (string or hash table) for SESSION.
Returns a plist (:id :provider :available :detail) or nil."
  (let* ((ht (and (hash-table-p item) item))
         (id (cond
              ((stringp item) (jcode-emacs-commands--string item))
              (ht (jcode-emacs-commands--string
                   (or (gethash "model" ht)
                       (gethash "id" ht)
                       (gethash "name" ht)
                       (gethash "value" ht))))))
         (provider (and ht (jcode-emacs-commands--string
                            (gethash "provider" ht))))
         (route (and id (jcode-emacs-commands--route-for session id provider)))
         (provider (or provider
                       (and route
                            (jcode-emacs-commands--string
                             (gethash "provider" route)))))
         (available-cell (cond
                          ((and ht (not (eq (gethash "available" ht 'missing)
                                            'missing)))
                           (gethash "available" ht))
                          (route (gethash "available" route 'missing))
                          (t 'missing)))
         (available (if (eq available-cell 'missing)
                        'unknown
                      (jcode-emacs-commands--truthy-p available-cell)))
         (detail (or (and ht (jcode-emacs-commands--string
                              (gethash "detail" ht)))
                     (and route (jcode-emacs-commands--string
                                 (gethash "detail" route))))))
    (when id
      (list :id id :provider provider :available available :detail detail))))

(defun jcode-emacs-commands--model-entries (session models)
  "Normalize MODELS into entry plists for SESSION."
  (delq nil (mapcar (lambda (item)
                      (jcode-emacs-commands--model-entry session item))
                    models)))

(defun jcode-emacs-commands--model-display (entry)
  "Return provider/model display text for ENTRY."
  (let ((provider (plist-get entry :provider))
        (id (plist-get entry :id)))
    (if provider (format "%s/%s" provider id) id)))

(defun jcode-emacs-commands--model-annotation (entry current)
  "Return completion annotation for ENTRY given CURRENT model id."
  (let ((parts nil)
        (available (plist-get entry :available))
        (detail (plist-get entry :detail)))
    (cond
     ((eq available t) (push "available" parts))
     ((eq available 'unknown) nil)
     (t (push (if detail
                  (format "unavailable: %s" detail)
                "unavailable")
              parts)))
    (when (and (stringp current)
               (equal (plist-get entry :id) current))
      (push "[current]" parts))
    (if parts (concat "  " (mapconcat #'identity parts " · ")) "")))

(defun jcode-emacs-commands-list-models (session &optional callback)
  "Send `list_models' for SESSION, refreshing any cached list.
Stores the reply on SESSION and calls CALLBACK with the model list.
Errors are shown readably in the transcript and minibuffer."
  (let ((conn (jcode-emacs-commands--connection session)))
    (jcode-emacs-protocol-request
     conn "list_models"
     (list (cons "session_id" (jcode-emacs--session-id session)))
     (lambda (frame)
       (cond
        ((jcode-emacs-commands--error-p frame)
         (let ((msg (or (gethash "message" frame) "unknown error")))
           (jcode-emacs-render-insert-status
            session
            (format "list_models error: %s" msg)
            'error)
           (message "jcode-emacs: list_models error: %s" msg)))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "models"))
         (jcode-emacs-panels-handle-models session frame)
         (when callback
           (funcall callback (append (gethash "models" frame) nil))))))
     15)))

(defun jcode-emacs-commands-set-model (session model)
  "Send `set_model' for SESSION to MODEL.
Shows errors readably and reports success after `ok'/`model_info'."
  (let ((conn (jcode-emacs-commands--connection session)))
    (jcode-emacs-protocol-request
     conn "set_model"
     (list (cons "session_id" (jcode-emacs--session-id session))
           (cons "model" model))
     (lambda (frame)
       (cond
        ((jcode-emacs-commands--error-p frame)
         (let ((msg (or (gethash "message" frame) "unknown error")))
           (jcode-emacs-render-insert-status
            session
            (format "set_model error: %s" msg)
            'error)
           (message "jcode-emacs: set_model error: %s" msg)))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "model_info"))
         (jcode-emacs-panels-handle-model-info session frame)
         (message "jcode-emacs: model set to %s"
                  (or (gethash "model" frame) model)))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "ok"))
         (message "jcode-emacs: model switch requested: %s" model))))
     15)))

(defun jcode-emacs-commands--choose-model (session models current)
  "Prompt for a model from MODELS and switch SESSION to it.
CURRENT is used for the initial value and the `[current]' annotation.
Each candidate is shown as provider/model with availability and current
annotations."
  (let* ((current (or (and (stringp current) current)
                      (jcode-emacs--session-model session)))
         (entries (jcode-emacs-commands--model-entries session models))
         (displays nil)
         (ids (make-hash-table :test 'equal))
         (annotations (make-hash-table :test 'equal)))
    (dolist (entry entries)
      (let ((display (jcode-emacs-commands--model-display entry)))
        (unless (gethash display ids)
          (push display displays)
          (puthash display (plist-get entry :id) ids)
          (puthash display
                   (jcode-emacs-commands--model-annotation entry current)
                   annotations))))
    (setq displays (nreverse displays))
    (if (null displays)
        (progn
          (jcode-emacs-render-insert-status
           session "no models available" 'error)
          (message "jcode-emacs: no models available"))
      (let* ((initial (or (cl-find-if
                           (lambda (d)
                             (equal (gethash d ids) current))
                           displays)
                          current))
             (choice
              (let ((completion-extra-properties
                     (list :annotation-function
                           (lambda (cand)
                             (or (gethash cand annotations) "")))))
                (completing-read
                 (format "Model%s: "
                         (if (and (stringp current)
                                  (not (string-empty-p current)))
                             (format " (current %s)" current)
                           ""))
                 displays nil t nil nil
                 (and (stringp initial) initial)))))
        (when (and (stringp choice) (not (string-empty-p choice)))
          (let ((model (or (gethash choice ids) choice)))
            (jcode-emacs-commands-set-model session model)))))))

(defun jcode-emacs-select-model (&optional session)
  "Refresh `list_models' and choose a model for SESSION.
Always requests a fresh model list; choose from the reply with
provider/current/availability annotations and apply via `set_model'."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (jcode-emacs-commands-list-models
     session
     (lambda (models)
       (jcode-emacs-commands--choose-model
        session models
        (jcode-emacs--session-models-current session))))))

(defun jcode-emacs-set-model (&optional session model)
  "Set SESSION's model to MODEL, or prompt via `jcode-emacs-select-model'."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (if (and (stringp model) (not (string-empty-p model)))
        (jcode-emacs-commands-set-model session model)
      (jcode-emacs-select-model session))))

;;; Model routes view

(defvar-local jcode-emacs-models--session nil
  "Session shown in the current `jcode-emacs-models-mode' buffer.")

(defun jcode-emacs-commands--render-model-routes (session)
  "Render current model and route availability for SESSION."
  (let* ((buf (get-buffer-create jcode-emacs-models-buffer-name))
         (provider (jcode-emacs--session-provider session))
         (model (jcode-emacs--session-model session))
         (effort (jcode-emacs--session-reasoning-effort session))
         (routes (jcode-emacs-commands--routes session))
         (available-count 0))
    (dolist (route routes)
      (when (and (hash-table-p route)
                 (jcode-emacs-commands--truthy-p
                  (gethash "available" route)))
        (setq available-count (1+ available-count))))
    (with-current-buffer buf
      ;; Run the derived mode first: it calls `kill-all-local-variables',
      ;; which would otherwise clear the session binding on first render.
      (unless (derived-mode-p 'jcode-emacs-models-mode)
        (jcode-emacs-models-mode))
      (setq-local jcode-emacs-models--session session)
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert "# Models and routes\n\n")
        (insert (format "Current: %s\n"
                        (cond
                         ((and provider model)
                          (format "%s/%s" provider model))
                         (model model)
                         (t "-"))))
        (when (and (stringp effort) (not (string-empty-p effort)))
          (insert (format "Reasoning effort: %s\n" effort)))
        (if (null routes)
            (insert "\nRoutes: unavailable (no runtime_info yet)\n")
          (insert (format "\nRoutes (%d total, %d available):\n"
                          (length routes) available-count))
          (dolist (route routes)
            (when (hash-table-p route)
              (let* ((rm (jcode-emacs-commands--string
                          (gethash "model" route)))
                     (rp (jcode-emacs-commands--string
                          (gethash "provider" route)))
                     (api (jcode-emacs-commands--string
                           (gethash "api_method" route)))
                     (available-cell (gethash "available" route 'missing))
                     (available (if (eq available-cell 'missing)
                                    'unknown
                                  (jcode-emacs-commands--truthy-p
                                   available-cell)))
                     (detail (jcode-emacs-commands--string
                              (gethash "detail" route)))
                     (current-p (and (stringp model)
                                     (equal rm model)
                                     (or (null provider)
                                         (equal rp provider)))))
                (insert
                 (format "- [%s]%s %s%s%s\n"
                         (cond
                          ((eq available 'unknown) "?")
                          (available "available")
                          (t "unavailable"))
                         (if current-p " [current]" "")
                         (if (and rp rm) (format "%s/%s" rp rm)
                           (or rm rp "-"))
                         (if api (format " (%s)" api) "")
                         (if (and (not available) detail)
                             (format " — %s" detail)
                           "")))))))
        (goto-char (point-min))
        (setq buffer-read-only t))
      buf)))

(defun jcode-emacs-show-model-routes (&optional session)
  "Display SESSION's current model and available routes in a buffer.
Routes come from the latest `runtime_info' event, including availability
and details such as missing API keys."
  (interactive)
  (let ((session (or session (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (let ((buf (jcode-emacs-commands--render-model-routes session)))
      (when (called-interactively-p 'any)
        (unless noninteractive
          (let ((win (or (get-buffer-window buf)
                         (display-buffer
                          buf
                          '((display-buffer-reuse-window
                              display-buffer-pop-up-window)
                            (inhibit-same-window . t))))))
            (when (window-live-p win)
              (select-window win)))))
      buf)))

(define-derived-mode jcode-emacs-models-mode special-mode "jcode-models"
  "Major mode for the `*jcode-models*' model and route view.
\\{jcode-emacs-models-mode-map}")

(defun jcode-emacs-models-refresh ()
  "Refresh the current `*jcode-models*' buffer."
  (interactive)
  (let ((session (or jcode-emacs-models--session
                     (jcode-emacs-session-current))))
    (unless session
      (user-error "jcode-emacs: no session for current buffer"))
    (jcode-emacs-commands--render-model-routes session)))

(define-key jcode-emacs-models-mode-map (kbd "g") #'jcode-emacs-models-refresh)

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

(defun jcode-emacs-commands--side-window-enabled-p (session)
  "Return non-nil when SESSION has side-window content enabled.
A configured side-window source or a live side-panel/todo buffer means
the side window belongs to the session's layout."
  (or (jcode-emacs--session-side-window-source session)
      (and (boundp 'jcode-emacs-panels-side-panel-buffer-name)
           (get-buffer jcode-emacs-panels-side-panel-buffer-name))
      (and (boundp 'jcode-emacs-panels-todos-buffer-name)
           (get-buffer jcode-emacs-panels-todos-buffer-name))))

(defun jcode-emacs-restore-layout (&optional session)
  "Restore SESSION's canonical window layout.
SESSION defaults to `jcode-emacs-session-current' and may be a session
struct or session id.  In interactive use collapse the frame to the
transcript window above and the input window below (height from
`jcode-emacs-input-window-height'), put focus at the end of the input
buffer, and restore the session's side window when it is enabled and not
hidden.  Invoking this from any buffer uses the current session rather
than the current buffer.  In batch/noninteractive use the window layout
is left untouched.  Returns the session's input buffer."
  (interactive)
  (let* ((session (cond
                   ((jcode-emacs--session-p session) session)
                   ((stringp session) (jcode-emacs-session-get session))
                   (t (jcode-emacs-session-current))))
         (input nil))
    (unless session
      (user-error "jcode-emacs: no current session; run M-x jcode-emacs first"))
    (jcode-emacs-sessions--ensure-buffers session)
    (let ((chat (jcode-emacs--session-buffer session)))
      (unless (buffer-live-p chat)
        (user-error "jcode-emacs: transcript buffer is not available"))
      (setq input (jcode-emacs--session-input-buffer session))
      (unless (buffer-live-p input)
        (user-error "jcode-emacs: input buffer is not available"))
      (with-current-buffer input
        (goto-char (point-max)))
      (unless noninteractive
        (condition-case nil
            (delete-other-windows)
          (error nil))
        (set-window-buffer (selected-window) chat)
        (jcode-emacs-sessions--show-input-below input)
        (when (and (not (jcode-emacs--session-side-window-hidden session))
                   (jcode-emacs-commands--side-window-enabled-p session)
                   (fboundp 'jcode-emacs-side-window--show-source))
          (let ((source (or (jcode-emacs--session-side-window-source session)
                            'side-panel)))
            (when (or (not (fboundp 'jcode-emacs-side-window--source-available-p))
                      (jcode-emacs-side-window--source-available-p source))
              (condition-case nil
                  (jcode-emacs-side-window--show-source session source)
                (user-error nil)))))
        (let ((win (get-buffer-window input)))
          (when (window-live-p win)
            (select-window win)))
        (when (fboundp 'jcode-emacs-info-restore-windows)
          (ignore-errors (jcode-emacs-info-restore-windows session)))
        (let ((win (get-buffer-window input)))
          (when (window-live-p win)
            (select-window win)))
        (with-current-buffer input
          (goto-char (point-max)))))
    input))

;;; Command map

(defvar jcode-emacs-command-map
  (let ((map (make-sparse-keymap)))
    (define-key map (kbd "h") #'jcode-emacs-help)
    (define-key map (kbd "s") #'jcode-emacs-session-picker)
    (define-key map (kbd "n") #'jcode-emacs-new-session)
    (define-key map (kbd "d") #'jcode-emacs-set-working-directory)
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
    (define-key map (kbd "D") #'jcode-emacs-show-model-routes)
    (define-key map (kbd "v") #'jcode-emacs-attach-image)
    (define-key map (kbd "o") #'jcode-emacs-todos)
    (define-key map (kbd "I") #'jcode-emacs-insert-todos)
    (define-key map (kbd "e") #'jcode-emacs-focus-input)
    (define-key map (kbd "L") #'jcode-emacs-restore-layout)
    (define-key map (kbd "S") #'jcode-emacs-side-window-toggle)
    (define-key map (kbd "C") #'jcode-emacs-side-window-cycle-source)
    (define-key map (kbd "+") #'jcode-emacs-side-window-resize)
    (define-key map (kbd "T") #'jcode-emacs-side-window-treemacs)
    (define-key map (kbd "O") #'jcode-emacs-overview)
    (define-key map (kbd "M") #'jcode-emacs-memory)
    (define-key map (kbd "G") #'jcode-emacs-commits)
    (when (fboundp 'jcode-emacs-tools-expand-all-output)
      (define-key map (kbd "E") #'jcode-emacs-tools-expand-all-output))
    (when (fboundp 'jcode-emacs-tools-collapse-all-output)
      (define-key map (kbd "X") #'jcode-emacs-tools-collapse-all-output))
    (when (fboundp 'jcode-emacs-scroll-to-bottom)
      (define-key map (kbd "b") #'jcode-emacs-scroll-to-bottom))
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
