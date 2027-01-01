;;; jcode-emacs-info-windows.el --- overview/memory/commits info windows -*- lexical-binding: t; -*-

;;; Commentary:

;; Read-only floating information windows for jcode-emacs:
;; `*jcode-overview*' (local session/runtime state),
;; `*jcode-memory*' (runtime_command "memory") and
;; `*jcode-commits*' (local `git log' for the session working dir).

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'json)
(require 'button)
(require 'jcode-emacs-session)
(require 'jcode-emacs-protocol)
(require 'jcode-emacs-panels)

(defconst jcode-emacs-info-overview-buffer-name "*jcode-overview*"
  "Buffer name for the session overview window.")
(defconst jcode-emacs-info-memory-buffer-name "*jcode-memory*"
  "Buffer name for the memory runtime-command window.")
(defconst jcode-emacs-info-commits-buffer-name "*jcode-commits*"
  "Buffer name for the git commits window.")

(defvar-local jcode-emacs-info--kind nil
  "Kind of the current info buffer: `overview', `memory' or `commits'.")
(defvar-local jcode-emacs-info--session nil
  "Session struct associated with the current info buffer.")

(defvar jcode-emacs-use-posframe nil
  "When non-nil, show info windows in a posframe child frame.
Effective only when the posframe package is installed and Emacs runs
in graphical mode; otherwise info windows fall back to normal
`display-buffer' behavior.  The variable is `defcustom'-ed in
`jcode-emacs.el'.")

(defvar jcode-emacs-info--posframe-buffer nil
  "Buffer currently shown in the jcode info posframe, or nil.
Only one info posframe exists at a time; showing another kind hides
the previous one.")

(declare-function posframe-show "posframe")
(declare-function posframe-hide "posframe")
(declare-function posframe-poshandler-frame-corner "posframe")

(defun jcode-emacs-info--posframe-available-p ()
  "Return non-nil when posframe can be used to show info windows."
  (and jcode-emacs-use-posframe
       (fboundp 'posframe-show)
       (display-graphic-p)))

(defun jcode-emacs-info--posframe-hide ()
  "Hide the jcode info posframe if one is showing."
  (when (and (fboundp 'posframe-hide)
             (buffer-live-p jcode-emacs-info--posframe-buffer))
    (ignore-errors (posframe-hide jcode-emacs-info--posframe-buffer)))
  (setq jcode-emacs-info--posframe-buffer nil))

(defvar jcode-emacs-auto-info-windows '(overview)
  "Info windows to open automatically on session open/switch.
This variable is `defcustom'-ed in `jcode-emacs.el'.")

(defvar jcode-emacs-info--auto-opened-session nil
  "Session for which automatic info windows were last opened.
Repeated `jcode-emacs-sessions-show' calls for the same session do not
reopen windows the user closed; opening or switching to another session
triggers the automatic windows again.")

(defun jcode-emacs-info--auto-kinds ()
  "Return the deduplicated list of configured automatic info kinds."
  (let ((value (if (boundp 'jcode-emacs-auto-info-windows)
                   jcode-emacs-auto-info-windows
                 '(overview))))
    (delete-dups (copy-sequence (append value nil)))))

(defun jcode-emacs-info--buffer-name-for-kind (kind)
  "Return the info buffer name for KIND, or nil."
  (pcase kind
    ('overview jcode-emacs-info-overview-buffer-name)
    ('memory jcode-emacs-info-memory-buffer-name)
    ('commits jcode-emacs-info-commits-buffer-name)
    (_ nil)))

(defvar jcode-emacs-info-mode-map
  (let ((map (make-sparse-keymap)))
    (set-keymap-parent map special-mode-map)
    (define-key map (kbd "q") #'quit-window)
    (define-key map (kbd "g") #'jcode-emacs-info-refresh)
    map)
  "Keymap for `jcode-emacs-info-mode': `q' closes, `g' refreshes.")

(define-derived-mode jcode-emacs-info-mode special-mode "jcode-info"
  "Major mode for read-only jcode info windows.
\\{jcode-emacs-info-mode-map}"
  (setq buffer-read-only t)
  (setq-local jcode-emacs-info--kind nil)
  (setq-local jcode-emacs-info--session nil))

;;; Helpers

(defun jcode-emacs-info--resolve-session (session)
  "Return SESSION struct, a session id string lookup, or the current session."
  (let ((resolved (cond
                   ((jcode-emacs--session-p session) session)
                   ((stringp session) (jcode-emacs-session-get session))
                   (t (jcode-emacs-session-current)))))
    (unless resolved
      (user-error "jcode-emacs: no current session; run M-x jcode-emacs first"))
    resolved))

(defun jcode-emacs-info--get (obj key)
  "Return KEY from hash table OBJ or nil."
  (and (hash-table-p obj) (gethash key obj)))

(defun jcode-emacs-info--value (value)
  "Return a concise readable string for VALUE."
  (cond
   ((null value) "")
   ((stringp value) value)
   ((numberp value) (number-to-string value))
   ((eq value t) "true")
   ((memq value '(:false :json-false false)) "false")
   ((symbolp value) (symbol-name value))
   ((hash-table-p value) (jcode-emacs-info--json value))
   ((listp value)
    (mapconcat #'jcode-emacs-info--value (append value nil) ", "))
   (t (format "%s" value))))

(defun jcode-emacs-info--json (obj)
  "Return a pretty JSON string for OBJ, falling back to printed form."
  (condition-case nil
      (with-temp-buffer
        (insert (json-encode obj))
        (when (fboundp 'json-pretty-print)
          (json-pretty-print (point-min) (point-max)))
        (buffer-string))
    (error (format "%S" obj))))

(defun jcode-emacs-info--prepare-buffer (name kind session)
  "Prepare read-only buffer NAME for KIND and SESSION and return it."
  (let ((buf (get-buffer-create name)))
    (with-current-buffer buf
      (unless (derived-mode-p 'jcode-emacs-info-mode)
        (jcode-emacs-info-mode))
      (setq-local jcode-emacs-info--kind kind)
      (setq-local jcode-emacs-info--session session)
      (let ((dir (and session (jcode-emacs--session-working-dir session))))
        (when (and (stringp dir)
                   (not (string-empty-p dir))
                   (file-directory-p dir))
          (setq-local default-directory (file-name-as-directory dir)))))
    buf))

(defun jcode-emacs-info--write (buf text)
  "Replace BUF contents with TEXT, preserving read-only mode."
  (with-current-buffer buf
    (let ((inhibit-read-only t))
      (erase-buffer)
      (insert text)
      (goto-char (point-min))))
  buf)

(defun jcode-emacs-info--pop-up-without-replacing (buf)
  "Display BUF in a new window without selecting it or replacing buffers.
Returns the new window, or nil (with a message) when the frame cannot
be split safely."
  (let* ((selected (selected-window))
         (min-height (max 1 window-min-height))
         (candidates
          (cl-remove-if-not
           (lambda (win)
             (and (not (eq win selected))
                  (not (window-parameter win 'window-side))
                  (not (window-minibuffer-p win))
                  (>= (window-total-height win) (* 2 min-height))))
           (window-list (selected-frame) 'nomini)))
         (sorted (sort candidates
                       (lambda (a b)
                         (> (* (window-total-height a) (window-total-width a))
                            (* (window-total-height b) (window-total-width b))))))
         (target (or (car sorted)
                     (and (not (window-parameter selected 'window-side))
                          (not (window-minibuffer-p selected))
                          (>= (window-total-height selected) (* 2 min-height))
                          selected))))
    (if (not target)
        (progn
          (message "jcode-emacs: frame too small to open info window")
          nil)
      (let ((new (condition-case err
                     (split-window target nil 'below)
                   (error
                    (message "jcode-emacs: cannot open info window: %s"
                             (error-message-string err))
                    nil))))
        (when (window-live-p new)
          (set-window-buffer new buf))
        (when (window-live-p new) new)))))

(defun jcode-emacs-info--display (buf &optional no-select)
  "Display BUF interactively as a floating info window.
If BUF is already shown in a window, reuse and select that window
instead of calling `display-buffer', so refreshing does not replace a
neighbouring session input/transcript window.  With NO-SELECT non-nil
display the window without moving focus.  Display failures degrade to a
message instead of signaling."
  (unless noninteractive
    (let ((existing (get-buffer-window buf)))
      (cond
       ((jcode-emacs-info--posframe-available-p)
        (jcode-emacs-info--posframe-display buf))
       (existing
        (unless no-select
          (select-window existing)))
       (no-select
        (jcode-emacs-info--pop-up-without-replacing buf))
       (t
        (let ((win (condition-case err
                       (display-buffer
                        buf '((display-buffer-reuse-window
                                display-buffer-pop-up-window)
                              (inhibit-same-window . t)))
                     (error
                      (message "jcode-emacs: cannot display info window: %s"
                               (error-message-string err))
                      nil))))
          (when (window-live-p win)
            (select-window win)))))))
  buf)

(defun jcode-emacs-info--posframe-display (buf)
  "Show BUF in a posframe child frame anchored near the frame's top-right.
Only one info posframe is visible at a time; a posframe showing another
info buffer is hidden first.  On posframe errors degrade to a normal
window split so the content remains visible.  Returns BUF."
  (unless (eq jcode-emacs-info--posframe-buffer buf)
    (jcode-emacs-info--posframe-hide))
  (let* ((text (with-current-buffer buf (buffer-string)))
         (lines (split-string text "\n" t))
         (width (max 40 (min 100
                             (apply #'max 40
                                    (mapcar (lambda (line)
                                              (+ (string-width line) 2))
                                            lines)))))
         (height (min 30 (max 6 (length lines)))))
    (condition-case err
        (progn
          (posframe-show
           buf
           :position '(0.97 0.05)
           :poshandler #'posframe-poshandler-frame-corner
           :min-width width
           :min-height height
           :max-width 100
           :max-height 30
           :border-width 1
           :border-color "gray40"
           :internal-border-width 1
           :accept-focus nil)
          (setq jcode-emacs-info--posframe-buffer buf))
      (error
       (message "jcode-emacs: posframe display failed: %s"
                (error-message-string err))
       (jcode-emacs-info--pop-up-without-replacing buf))))
  buf)

(defun jcode-emacs-info--display-result (buf display)
  "Display BUF according to DISPLAY mode and return BUF.
DISPLAY nil selects the window, `no-select' shows without selecting,
and `none' leaves display untouched."
  (cond
   ((eq display 'none) buf)
   ((eq display 'no-select)
    (jcode-emacs-info--display buf t))
   (t (jcode-emacs-info--display buf))))

;;; Overview

(defun jcode-emacs-info--format-overview (session)
  "Render SESSION state into the overview text."
  (let* ((conn (jcode-emacs--session-connection session))
         (usage (jcode-emacs--session-usage session))
         (cap (jcode-emacs--session-context-cap session))
         (used (cond
                ((numberp (jcode-emacs-info--get usage "prompt_tokens"))
                 (jcode-emacs-info--get usage "prompt_tokens"))
                ((numberp (jcode-emacs-info--get usage "input"))
                 (jcode-emacs-info--get usage "input"))
                (t nil)))
         (todos-snapshot (jcode-emacs--session-todos session))
         (todos (append (jcode-emacs-info--get todos-snapshot "todos") nil))
         (done-count (cl-count-if
                      (lambda (todo)
                        (member (jcode-emacs-info--get todo "status")
                                '("completed" "done" "cancelled")))
                      todos))
         (side (jcode-emacs--session-side-panel session))
         (pages (append (jcode-emacs-info--get side "pages") nil))
         (runtime (jcode-emacs--session-runtime-info session))
         (routes (append (jcode-emacs-info--get runtime "routes") nil))
         (caps (jcode-emacs--connection-capabilities conn))
         (title (or (jcode-emacs--session-display-title session) "未命名"))
         (model (or (jcode-emacs-info--get runtime "model")
                    (jcode-emacs--session-model session)))
         (provider (or (jcode-emacs-info--get runtime "provider")
                       (jcode-emacs--session-provider session)))
         (effort (or (jcode-emacs-info--get runtime "reasoning_effort")
                     (jcode-emacs--session-reasoning-effort session)))
         (lines
          (list
           "# Overview"
           (format "Session: %s" (or (jcode-emacs--session-id session) ""))
           (format "Title: %s" title)
           (format "Working dir: %s"
                   (propertize
                    (or (jcode-emacs--session-working-dir session) "-")
                    'face 'jcode-emacs-link-face))
           (let ((status (or (jcode-emacs--session-status session) "idle")))
             (format "Status: %s %s"
                     (propertize
                      (jcode-emacs-panels--status-glyph status)
                      'face (jcode-emacs-panels--status-face status))
                     status))
           (format "Connection phase: %s"
                   (or (jcode-emacs--session-connection-phase session) "-"))
           (format "Model: %s"
                   (cond
                    ((and provider model) (format "%s/%s" provider model))
                    (model model)
                    (t "-")))
           (format "Reasoning effort: %s" (or effort "-"))
           (format "Auth: %s%s"
                   (or (jcode-emacs-info--get runtime "auth_method") "-")
                   (let ((acct (jcode-emacs-info--get runtime "account_label")))
                     (if (and (stringp acct) (not (string-empty-p acct)))
                         (format " (%s)" acct)
                       "")))
           (format "Context: %s / %s"
                   (if (numberp used) (jcode-emacs-panels--format-tokens used) "-")
                   (if (numberp cap) (jcode-emacs-panels--format-tokens cap) "-"))
           (format "Todos: %d done / %d total" done-count (length todos))
           (format "Side panel: %d page(s)" (length pages))
           (format "Runtime routes: %d%s" (length routes)
                   (if routes
                       (concat " [" (mapconcat
                                     (lambda (route)
                                       (let ((p (jcode-emacs-info--get route "provider"))
                                             (m (jcode-emacs-info--get route "model")))
                                         (cond
                                          ((and p m) (format "%s/%s" p m))
                                          (m m)
                                          (p p)
                                          (t "?"))))
                                     routes ", ") "]")
                     ""))
           (format "Capabilities: %s"
                   (if caps (mapconcat #'identity caps ", ") "(none)"))
           (format "Last error: %s" (or (jcode-emacs--session-last-error session) "-")))))
    (concat (mapconcat #'identity lines "\n") "\n")))

(defun jcode-emacs-info--render-overview (session)
  "Render overview for SESSION into its buffer."
  (let ((buf (jcode-emacs-info--prepare-buffer
              jcode-emacs-info-overview-buffer-name 'overview session)))
    (jcode-emacs-info--write buf (jcode-emacs-info--format-overview session))))

(defun jcode-emacs-info-handle-runtime-info (session frame)
  "Store `runtime_info' FRAME on SESSION and refresh its overview buffer."
  (when (hash-table-p frame)
    (setf (jcode-emacs--session-runtime-info session) frame))
  (let ((buf (get-buffer jcode-emacs-info-overview-buffer-name)))
    (when (and (buffer-live-p buf)
               (eq (buffer-local-value 'jcode-emacs-info--session buf) session))
      (jcode-emacs-info--write buf (jcode-emacs-info--format-overview session))))
  session)

(defun jcode-emacs-overview (&optional session display)
  "Show a read-only overview window for SESSION (default: current session).
DISPLAY follows `jcode-emacs-info--display-result': nil selects the
window, `no-select' does not move focus, `none' only updates the buffer."
  (interactive)
  (let* ((session (jcode-emacs-info--resolve-session session))
         (conn (jcode-emacs--session-connection session))
         (buf (jcode-emacs-info--render-overview session)))
    (when (and (jcode-emacs-session--connection-live-p conn)
               (jcode-emacs-protocol-capability-p conn "runtime_info"))
      (ignore-errors
        (jcode-emacs-protocol-request
         conn "get_runtime_info"
         (list (cons "session_id" (jcode-emacs--session-id session)))
         (lambda (frame)
           (cond
            ((and (hash-table-p frame)
                  (equal (gethash "ev" frame) "runtime_info"))
             (jcode-emacs-info-handle-runtime-info session frame))
            ((and (hash-table-p frame)
                  (equal (gethash "ev" frame) "error"))
             (let ((msg (or (gethash "message" frame) "unknown error")))
               (message "jcode-emacs: get_runtime_info error: %s" msg)))))
         5)))
    (jcode-emacs-info--display-result buf display)))

;;; Memory

(defun jcode-emacs-info--format-memory (session result)
  "Render memory runtime-command RESULT for SESSION."
  (let* ((data (jcode-emacs-info--get result "data"))
         (message (jcode-emacs-info--get result "message"))
         (activity (jcode-emacs-info--get data "activity"))
         (agent (jcode-emacs-info--get activity "agent"))
         (session-activity (jcode-emacs-info--get activity "session"))
         (injections (jcode-emacs-info--get session-activity "memory_injections"))
         (messages (jcode-emacs-info--get session-activity "messages"))
         (lines
          (list
           "# Memory"
           (format "Session: %s" (or (jcode-emacs--session-id session) ""))
           (format "Command: %s" (or (jcode-emacs-info--get result "command") "memory"))
           (format "Enabled: %s" (jcode-emacs-info--value (jcode-emacs-info--get data "enabled")))
           (format "Pipeline active: %s"
                   (jcode-emacs-info--value (jcode-emacs-info--get data "pipeline_active")))
           (format "Agent memory_enabled: %s"
                   (jcode-emacs-info--value (jcode-emacs-info--get agent "memory_enabled")))
           (format "Memory injections: %s"
                   (jcode-emacs-info--value (jcode-emacs-info--get injections "count")))
           (format "Session messages: %s"
                   (jcode-emacs-info--value (jcode-emacs-info--get messages "count")))
           ""
           "## Message"
           (let ((m (if (stringp message) message "")))
             (if (string-empty-p m) "(empty)" m))
           ""
           "## Data"
           (jcode-emacs-info--json data))))
    (concat (mapconcat #'identity lines "\n") "\n")))

(defun jcode-emacs-info--render-memory-error (session notice)
  "Render a readable memory error NOTICE for SESSION."
  (let ((buf (jcode-emacs-info--prepare-buffer
              jcode-emacs-info-memory-buffer-name 'memory session)))
    (jcode-emacs-info--write
     buf
     (concat "# Memory\n"
             (format "Session: %s\n" (or (jcode-emacs--session-id session) ""))
             "\n"
             notice "\n"))))

(defun jcode-emacs-info-handle-runtime-command-result (session frame)
  "Store a memory runtime result FRAME for SESSION and refresh its buffer."
  (when (and (hash-table-p frame)
             (equal (jcode-emacs-info--get frame "command") "memory"))
    (setf (jcode-emacs--session-memory-result session) frame)
    (let ((buf (get-buffer jcode-emacs-info-memory-buffer-name)))
      (when (and (buffer-live-p buf)
                 (eq (buffer-local-value 'jcode-emacs-info--session buf) session))
        (jcode-emacs-info--write buf (jcode-emacs-info--format-memory session frame)))))
  session)

(defun jcode-emacs-memory (&optional session display)
  "Open the read-only memory info window for SESSION.
Sends `runtime_command' with command \"memory\" and renders its
`message' and `data'; capability/connection/errors show readable text.
DISPLAY is handled as in `jcode-emacs-overview'."
  (interactive)
  (let* ((session (jcode-emacs-info--resolve-session session))
         (conn (jcode-emacs--session-connection session))
         (buf (jcode-emacs-info--prepare-buffer
               jcode-emacs-info-memory-buffer-name 'memory session)))
    (cond
     ((not (jcode-emacs-session--connection-live-p conn))
      (jcode-emacs-info--write
       buf
       (concat "# Memory\n"
               (format "Session: %s\n\n" (or (jcode-emacs--session-id session) ""))
               "Not connected; open a session connection first.\n")))
     ((not (jcode-emacs-protocol-capability-p conn "runtime_commands"))
      (jcode-emacs-info--write
       buf
       (concat "# Memory\n"
               (format "Session: %s\n\n" (or (jcode-emacs--session-id session) ""))
               "This bridge does not advertise the `runtime_commands' capability; memory is unavailable.\n")))
     (t
      (jcode-emacs-info--write
       buf
       (concat "# Memory\n"
               (format "Session: %s\n\n" (or (jcode-emacs--session-id session) ""))
               "Querying memory...\n"))
      (ignore-errors
        (jcode-emacs-protocol-request
         conn "runtime_command"
         (list (cons "session_id" (jcode-emacs--session-id session))
               (cons "command" "memory")
               (cons "args" []))
         (lambda (frame)
           (cond
            ((and (hash-table-p frame)
                  (equal (gethash "ev" frame) "error"))
             (jcode-emacs-info--render-memory-error
              session
              (format "Memory query failed: %s"
                      (or (gethash "message" frame) "unknown error"))))
            ((and (hash-table-p frame)
                  (equal (gethash "ev" frame) "runtime_command_result"))
             (jcode-emacs-info-handle-runtime-command-result session frame))
            (t
             (jcode-emacs-info--render-memory-error
              session "Memory query returned an unexpected reply."))))
         15))))
    (jcode-emacs-info--display-result buf display)))

;;; Commits

(defun jcode-emacs-info--git-log (dir)
  "Run git log in DIR, returning (STATUS . DATA).
STATUS is `ok', `empty' or `error'; DATA is a list of parsed entries
or an error string."
  (cond
   ((not (and (stringp dir) (not (string-empty-p dir))
              (file-directory-p dir)))
    (list 'error (format "Working directory not found: %s" (or dir "-"))))
   ((not (executable-find "git"))
    (list 'error "git executable not found"))
   (t
    (condition-case err
        (with-temp-buffer
          (let* ((default-directory (file-name-as-directory dir))
                 (status (call-process
                          "git" nil t nil "log" "-n" "20" "--date=short"
                          "--pretty=format:%h%x1f%ad%x1f%an%x1f%D%x1f%s")))
            (cond
             ((and (integerp status) (zerop status))
              (let ((lines (split-string (buffer-string) "\n" t)))
                (if (null lines)
                    (list 'empty nil)
                  (let ((entries
                         (mapcar
                          (lambda (line)
                            (let* ((fields (split-string line "\x1f" nil))
                                   (hash (or (nth 0 fields) ""))
                                   (date (or (nth 1 fields) ""))
                                   (author (or (nth 2 fields) ""))
                                   (refs (or (nth 3 fields) ""))
                                   (subject (mapconcat #'identity (nthcdr 4 fields) "\x1f")))
                              (list hash date author refs subject)))
                          lines)))
                    (list 'ok entries)))))
             (t
              (let ((err (string-trim (buffer-string))))
                (cond
                 ((string-match-p "does not have any commits yet" err)
                  (list 'empty nil))
                 (t
                  (list 'error
                        (if (string-empty-p err)
                            "Not a git repository or git log failed"
                          err)))))))))
      (file-missing
       (list 'error "git executable not found"))
      (error
       (list 'error (error-message-string err)))))))

(defun jcode-emacs-info--copy-hash (button)
  "Copy BUTTON's commit hash to the kill ring."
  (let ((hash (button-get button 'hash)))
    (when (stringp hash)
      (kill-new hash)
      (message "Copied commit %s" hash))))

(defun jcode-emacs-info--render-commits (session)
  "Render local git commits for SESSION's working dir."
  (let* ((buf (jcode-emacs-info--prepare-buffer
               jcode-emacs-info-commits-buffer-name 'commits session))
         (dir (jcode-emacs--session-working-dir session))
         (result (jcode-emacs-info--git-log dir))
         (status (car result))
         (data (cadr result)))
    (with-current-buffer buf
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert "# Commits\n")
        (insert (format "Directory: %s\n\n"
                        (propertize (or dir "-") 'face 'jcode-emacs-link-face)))
        (pcase status
          ('ok
           (dolist (entry data)
             (let ((hash (nth 0 entry))
                   (date (nth 1 entry))
                   (author (nth 2 entry))
                   (refs (nth 3 entry))
                   (subject (nth 4 entry)))
               (insert (propertize "● " 'face 'jcode-emacs-commit-face))
               (if (fboundp 'insert-text-button)
                   (insert-text-button
                    hash
                    'action #'jcode-emacs-info--copy-hash
                    'follow-link t
                    'hash hash)
                 (insert hash))
               (insert (format "  %s  %s%s  %s\n"
                               date author
                               (if (string-empty-p refs)
                                   ""
                                 (format " [%s]" refs))
                               subject)))))
          ('empty
           (insert "(no commits)\n"))
          ('error
           (insert (format "Unable to read commits: %s\n" data))))
        (goto-char (point-min))))
    buf))

;;; Refresh

(defun jcode-emacs-info-refresh ()
  "Refresh the current info buffer (`g').
If the buffer has no visible window, only its contents are updated;
refreshing never reopens a window the user closed."
  (interactive)
  (let ((kind jcode-emacs-info--kind)
        (session jcode-emacs-info--session)
        (display (if (get-buffer-window (current-buffer))
                     'no-select
                   'none)))
    (pcase kind
      ('overview (jcode-emacs-overview session display))
      ('memory (jcode-emacs-memory session display))
      ('commits (jcode-emacs-commits session display))
      (_ (user-error "jcode-emacs: current buffer is not a jcode info buffer")))))

(defun jcode-emacs-commits (&optional session display)
  "Show recent git commits for SESSION's working directory.
DISPLAY is handled as in `jcode-emacs-overview'."
  (interactive)
  (let* ((session (jcode-emacs-info--resolve-session session))
         (buf (jcode-emacs-info--render-commits session)))
    (jcode-emacs-info--display-result buf display)))

(defun jcode-emacs-info-auto-open (session)
  "Open configured automatic info windows for SESSION without selecting.
Runs only once per session open/switch in interactive use, respects
`jcode-emacs-auto-info-windows', and degrades to a message on errors.
Returns the list of info buffers opened."
  (let (opened)
    (when (and session
               (not noninteractive)
               (not (eq jcode-emacs-info--auto-opened-session session)))
      (setq jcode-emacs-info--auto-opened-session session)
      (dolist (kind (jcode-emacs-info--auto-kinds))
        (condition-case err
            (let ((buf (pcase kind
                         ('overview (jcode-emacs-overview session 'no-select))
                         ('memory (jcode-emacs-memory session 'no-select))
                         ('commits (jcode-emacs-commits session 'no-select))
                         (_ nil))))
              (when buf
                (push buf opened)))
          (error
           (message "jcode-emacs: cannot open %s info window: %s"
                    kind (error-message-string err))))))
    (nreverse opened)))

(defun jcode-emacs-info-restore-windows (session)
  "Redisplay existing automatic info buffers for SESSION without selecting.
Only buffers for SESSION that are still live and listed in
`jcode-emacs-auto-info-windows' are shown; new buffers are not created."
  (when (and session (not noninteractive))
    (dolist (kind (jcode-emacs-info--auto-kinds))
      (let* ((name (jcode-emacs-info--buffer-name-for-kind kind))
             (buf (and name (get-buffer name))))
        (when (and (buffer-live-p buf)
                   (eq (buffer-local-value 'jcode-emacs-info--session buf)
                       session))
          (jcode-emacs-info--display buf t))))))

(provide 'jcode-emacs-info-windows)

;;; jcode-emacs-info-windows.el ends here
