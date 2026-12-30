;;; jcode-emacs-panels.el --- todo, side panel, usage and header-line -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; Panel state and header-line data for jcode-emacs: `todo_state' fills
;; `*jcode-todos*' with whole-snapshot replacement, `side_panel_state'
;; replaces `*jcode-side-panel*' and closes its window on an empty
;; snapshot, and `model_info' / `token_usage' / `context_cap_changed'
;; feed the header line: model, status, context usage, latest turn usage.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'jcode-emacs-session)
(require 'jcode-emacs-render)

(defconst jcode-emacs-panels-todos-buffer-name "*jcode-todos*"
  "Buffer name holding the latest rendered todo snapshot.")

(defconst jcode-emacs-panels-side-panel-buffer-name "*jcode-side-panel*"
  "Buffer name holding the latest rendered side-panel snapshot.")

;;; Small formatting helpers

(defun jcode-emacs-panels--format-tokens (n)
  "Format token count N compactly (for example 12000 -> \"12k\")."
  (cond
   ((not (numberp n)) "0")
   ((>= n 1000000)
    (let ((m (/ n 1000000.0)))
      (if (= m (round m))
          (format "%dM" (round m))
        (format "%.1fM" m))))
   ((>= n 1000)
    (let ((k (/ n 1000.0)))
      (if (= k (round k))
          (format "%dk" (round k))
        (format "%.1fk" k))))
   (t (format "%d" n))))

(defun jcode-emacs-panels--value-string (value)
  "Return a readable string for VALUE from a snapshot object."
  (cond
   ((null value) "")
   ((stringp value) value)
   ((numberp value) (number-to-string value))
   ((symbolp value) (symbol-name value))
   ((hash-table-p value)
    (let (parts)
      (maphash (lambda (k v)
                 (let ((s (jcode-emacs-panels--value-string v)))
                   (unless (string-empty-p s)
                     (push (format "%s=%s" k s) parts))))
               value)
      (mapconcat #'identity (sort parts #'string<) ", ")))
   ((listp value)
    (mapconcat #'identity
               (delq nil (mapcar #'jcode-emacs-panels--value-string value))
               ", "))
   (t (format "%s" value))))

(defun jcode-emacs-panels--status-glyph (status)
  "Return the TUI glyph for todo/session STATUS."
  (pcase status
    ((or "completed" "done" "success") "✓")
    ((or "failed" "error") "✗")
    ((or "in_progress" "running" "generating" "streaming") "●")
    ((or "timeout" "waiting") "◷")
    ((or "background" "background_running") "▶")
    ((or "idle" "connecting" "queued") "·")
    (_ "○")))

(defun jcode-emacs-panels--status-face (status)
  "Return the semantic face for todo/session STATUS."
  (pcase status
    ((or "completed" "done" "success") 'jcode-emacs-success-face)
    ((or "failed" "error") 'jcode-emacs-error-icon-face)
    ((or "in_progress" "running" "generating" "streaming"
         "background" "background_running") 'jcode-emacs-running-face)
    ((or "timeout" "waiting") 'jcode-emacs-timeout-face)
    ((or "idle" "connecting" "queued") 'jcode-emacs-idle-face)
    (_ 'jcode-emacs-pending-face)))

(defun jcode-emacs-panels--status-checkbox (status)
  "Return a propertized status glyph for todo STATUS."
  (propertize (jcode-emacs-panels--status-glyph status)
              'face (jcode-emacs-panels--status-face status)))

;;; Header line

(defun jcode-emacs-panels--header-title (session)
  "Return the title text for SESSION's transcript header.
An untitled session falls back to its `working_dir' as display title;
show only that directory's basename so the transcript header does not
repeat the full path already shown in the input header."
  (let* ((title (jcode-emacs--session-display-title session))
         (dir (jcode-emacs--session-working-dir session)))
    (when (and (stringp title) (not (string-empty-p title)))
      (let* ((title-path (directory-file-name (expand-file-name title)))
             (dir-path (and (stringp dir)
                            (not (string-empty-p dir))
                            (directory-file-name (expand-file-name dir))))
             (same-dir (and dir-path (equal title-path dir-path))))
        (if same-dir
            (let ((base (file-name-nondirectory title-path)))
              (if (string-empty-p base) title-path base))
          title)))))

(defun jcode-emacs-panels-header-line (session)
  "Return the transcript header-line string for SESSION.
Segments: title, status, context usage, latest turn usage, plus
background progress when available.  Model lives in the input buffer
header line (see `jcode-emacs-input-header-line')."
  (if (null session)
      ""
    (let* ((title (jcode-emacs-panels--header-title session))
           (status (or (jcode-emacs--session-status session) "idle"))
           (phase (jcode-emacs--session-connection-phase session))
           (turn-active (jcode-emacs-session-turn-active-p session))
           (status-part (concat status
                                (if (and (stringp phase)
                                         (not (string-empty-p phase)))
                                    (format " (%s)" phase)
                                  "")
                                (if turn-active " turn active" "")))
           (usage (jcode-emacs--session-usage session))
           (cap (jcode-emacs--session-context-cap session))
           (used (and (hash-table-p usage)
                      (let ((prompt (gethash "prompt_tokens" usage))
                            (input (gethash "input" usage)))
                        (cond
                         ((numberp prompt) prompt)
                         ((numberp input) input)
                         (t nil)))))
           (ctx-part
            (cond
             ((not (numberp used)) "ctx -")
             ((and (numberp cap) (> cap 0))
              (format "ctx %s/%s (%d%%)"
                      (jcode-emacs-panels--format-tokens used)
                      (jcode-emacs-panels--format-tokens cap)
                      (round (* 100.0 (/ (float used) cap)))))
             (t (format "ctx %s" (jcode-emacs-panels--format-tokens used)))))
           (turn-usage (jcode-emacs--session-last-turn-usage session))
           (tin (and (hash-table-p turn-usage) (gethash "input" turn-usage)))
           (tout (and (hash-table-p turn-usage) (gethash "output" turn-usage)))
           ;; `token_usage' is the latest provider call, not a turn total.
           (turn-part (if (and (numberp tin) (numberp tout))
                          (format "in %d / out %d" tin tout)
                        "in - / out -"))
           (parts nil))
      (when (and (stringp title) (not (string-empty-p title)))
        (push (propertize (format "[%s]" title)
                          'face 'jcode-emacs-header-session-face)
              parts))
      (push (concat (propertize
                     (jcode-emacs-panels--status-glyph status)
                     'face (jcode-emacs-panels--status-face status))
                    " " status-part)
            parts)
      (push (propertize ctx-part 'face 'jcode-emacs-info-face) parts)
      (push turn-part parts)
      (when (fboundp 'jcode-emacs-tools-background-summary)
        (let ((bg (jcode-emacs-tools-background-summary session)))
          (when bg (push bg parts))))
      (mapconcat #'identity (nreverse parts) " · "))))

;;; Model / usage / context

(defun jcode-emacs-panels-handle-model-info (session frame)
  "Apply `model_info' FRAME to SESSION and refresh the header line."
  (let ((provider (gethash "provider" frame))
        (model (gethash "model" frame))
        (effort (gethash "reasoning_effort" frame)))
    (when (stringp provider)
      (setf (jcode-emacs--session-provider session) provider))
    (when (stringp model)
      (setf (jcode-emacs--session-model session) model))
    (when effort
      (setf (jcode-emacs--session-reasoning-effort session)
            (if (stringp effort) effort nil)))
    (jcode-emacs-render-refresh-header session)))

(defun jcode-emacs-panels-handle-token-usage (session frame)
  "Apply `token_usage' FRAME to SESSION and refresh the header line."
  (setf (jcode-emacs--session-usage session) frame
        (jcode-emacs--session-last-turn-usage session) frame)
  (let ((budget (gethash "effective_budget" frame)))
    (when (numberp budget)
      (setf (jcode-emacs--session-context-cap session) budget)))
  (jcode-emacs-render-refresh-header session))

(defun jcode-emacs-panels-handle-context-cap-changed (session frame)
  "Apply `context_cap_changed' FRAME to SESSION and refresh the header line."
  (let ((effective (gethash "effective_budget" frame))
        (max-tokens (gethash "max_context_tokens" frame)))
    (setf (jcode-emacs--session-context-cap session)
          (cond
           ((numberp effective) effective)
           ((numberp max-tokens) max-tokens)
           (t nil)))
    (jcode-emacs-render-refresh-header session)))

(defun jcode-emacs-panels-handle-models (session frame)
  "Cache `models' FRAME on SESSION and refresh the header line."
  (let ((models (append (gethash "models" frame) nil))
        (current (gethash "current" frame)))
    (setf (jcode-emacs--session-models session) models
          (jcode-emacs--session-models-current session) current)
    (when (stringp current)
      (setf (jcode-emacs--session-model session) current))
    (jcode-emacs-render-refresh-header session)))

(defun jcode-emacs-panels-handle-runtime-info (session frame)
  "Store `runtime_info' FRAME (routes/availability) on SESSION."
  (setf (jcode-emacs--session-runtime-info session) frame)
  (let ((provider (gethash "provider" frame))
        (model (gethash "model" frame)))
    (when (stringp provider)
      (setf (jcode-emacs--session-provider session) provider))
    (when (stringp model)
      (setf (jcode-emacs--session-model session) model)))
  (jcode-emacs-render-refresh-header session))

;;; Todo panel

(defun jcode-emacs-panels-format-todos (snapshot)
  "Return the rendered text for todo SNAPSHOT, including its plan."
  (let* ((todos (append (and (hash-table-p snapshot)
                             (gethash "todos" snapshot))
                        nil))
         (plan (and (hash-table-p snapshot) (gethash "plan" snapshot)))
         (goals (append (and (hash-table-p snapshot)
                             (gethash "goals" snapshot))
                        nil))
         (running (append (and (hash-table-p snapshot)
                               (gethash "running_background_tasks" snapshot))
                          nil))
         (lines (list "# Todos")))
    (when (hash-table-p plan)
      (let ((title (jcode-emacs-panels--value-string (gethash "title" plan)))
            (intent (jcode-emacs-panels--value-string
                     (gethash "user_intention" plan)))
            (understanding (jcode-emacs-panels--value-string
                            (gethash "understands_user_intent" plan))))
        (unless (string-empty-p title)
          (push (format "Plan: %s" title) lines))
        (unless (string-empty-p intent)
          (push (format "Intent: %s" intent) lines))
        (unless (string-empty-p understanding)
          (push (format "Understanding: %s" understanding) lines))))
    (dolist (goal goals)
      (when (hash-table-p goal)
        (let ((text (jcode-emacs-panels--value-string
                     (or (gethash "text" goal) (gethash "content" goal)
                         (gethash "group" goal)))))
          (unless (string-empty-p text)
            (push (format "Goal: %s" text) lines)))))
    (dolist (todo todos)
      (when (hash-table-p todo)
        (let* ((status (or (gethash "status" todo) "pending"))
               (content (or (gethash "content" todo) ""))
               (id (jcode-emacs-panels--value-string (gethash "id" todo)))
               (priority (jcode-emacs-panels--value-string
                          (gethash "priority" todo)))
               (group (jcode-emacs-panels--value-string
                       (gethash "group" todo)))
               (details nil))
          (unless (string-empty-p id)
            (push (format "id=%s" id) details))
          (unless (string-empty-p priority)
            (push (format "priority=%s" priority) details))
          (unless (string-empty-p group)
            (push (format "group=%s" group) details))
          (push (format "- [%s] (%s) %s%s"
                        (jcode-emacs-panels--status-checkbox status)
                        status content
                        (if details
                            (concat " [" (mapconcat #'identity
                                                    (nreverse details)
                                                    ", ")
                                    "]")
                          ""))
                lines))))
    (unless todos
      (push "(no todos)" lines))
    (when running
      (push (format "Running tasks: %s"
                    (mapconcat #'jcode-emacs-panels--value-string running ", "))
            lines))
    (concat (mapconcat #'identity (nreverse lines) "\n") "\n")))

(defun jcode-emacs-panels--render-todos (snapshot)
  "Render SNAPSHOT into `*jcode-todos*', replacing its contents."
  (let ((buf (get-buffer-create jcode-emacs-panels-todos-buffer-name))
        (text (jcode-emacs-panels-format-todos snapshot)))
    (with-current-buffer buf
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert text)
        (goto-char (point-min))))
    buf))

(defun jcode-emacs-panels-handle-todo-state (session frame)
  "Apply `todo_state' FRAME to SESSION and replace `*jcode-todos*'."
  (let ((snapshot (gethash "state" frame)))
    (setf (jcode-emacs--session-todos session) snapshot)
    (jcode-emacs-panels--render-todos snapshot)))

(defun jcode-emacs-panels-insert-todos (session)
  "Insert the current todo snapshot inline into SESSION's transcript."
  (let* ((snapshot (jcode-emacs--session-todos session))
         (text (if snapshot
                   (jcode-emacs-panels-format-todos snapshot)
                 "# Todos\n(no todos)\n")))
    (jcode-emacs-render-insert-status session text 'system)))

;;; Side panel

(defun jcode-emacs-panels-format-side-panel (snapshot)
  "Return the rendered Markdown text for side-panel SNAPSHOT."
  (let* ((pages (append (and (hash-table-p snapshot)
                             (gethash "pages" snapshot))
                        nil))
         (focus (and (hash-table-p snapshot)
                     (gethash "focused_page_id" snapshot)))
         (lines (list "# Side Panel")))
    (dolist (page pages)
      (when (hash-table-p page)
        (let ((title (or (gethash "title" page) "(untitled)"))
              (id (gethash "id" page))
              (file (jcode-emacs-panels--value-string
                     (gethash "file_path" page)))
              (content (or (gethash "content" page) "")))
          (push (format "## %s%s" title
                        (if (equal id focus) " [focused]" ""))
                lines)
          (unless (string-empty-p file)
            (push (format "_%s_" file) lines))
          (push content lines))))
    (concat (mapconcat #'identity (nreverse lines) "\n") "\n")))

(defun jcode-emacs-panels--render-side-panel (snapshot)
  "Render SNAPSHOT into `*jcode-side-panel*', replacing old contents."
  (let ((buf (get-buffer-create jcode-emacs-panels-side-panel-buffer-name))
        (text (jcode-emacs-panels-format-side-panel snapshot)))
    (with-current-buffer buf
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert text)
        (goto-char (point-min))))
    buf))

(defun jcode-emacs-panels--close-side-panel ()
  "Close windows showing `*jcode-side-panel*' and kill its buffer."
  (let ((buf (get-buffer jcode-emacs-panels-side-panel-buffer-name)))
    (when (buffer-live-p buf)
      (dolist (win (get-buffer-window-list buf nil t))
        (ignore-errors (delete-window win)))
      (when (buffer-live-p buf)
        (kill-buffer buf)))))

(defun jcode-emacs-panels-handle-side-panel-state (session frame)
  "Apply `side_panel_state' FRAME to SESSION.
The snapshot replaces the previous panel; an empty snapshot closes the
side-panel window and buffer."
  (let* ((snapshot (gethash "snapshot" frame))
         (pages (append (and (hash-table-p snapshot)
                             (gethash "pages" snapshot))
                        nil)))
    (setf (jcode-emacs--session-side-panel session) snapshot)
    (if (or (null snapshot) (null pages))
        (jcode-emacs-panels--close-side-panel)
      (let ((buf (jcode-emacs-panels--render-side-panel snapshot)))
        (unless noninteractive
          (if (fboundp 'jcode-emacs-side-window-auto-show)
              (jcode-emacs-side-window-auto-show session buf)
            (unless (get-buffer-window buf)
              (display-buffer
               buf
               '((display-buffer-in-side-window)
                 (side . right) (slot . 0) (window-width . 0.4))))))
        buf))))

(provide 'jcode-emacs-panels)

;;; jcode-emacs-panels.el ends here
