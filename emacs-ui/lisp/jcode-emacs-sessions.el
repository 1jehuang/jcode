;;; jcode-emacs-sessions.el --- session picker and lifecycle -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; Session management for jcode-emacs: `list_sessions' picker (title,
;; directory, updated time, saved/archived flags), create/attach/fork/
;; transfer, archive/restore/rename, duplicate-open buffer reuse and
;; reconnect.  Killing a transcript buffer only detaches it locally;
;; it never archives the daemon session.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'time-date)
(require 'jcode-emacs-protocol)
(require 'jcode-emacs-transport)
(require 'jcode-emacs-session)
(require 'jcode-emacs-render)
(require 'jcode-emacs-chat-mode)
(require 'jcode-emacs-input)

(declare-function jcode-emacs-info-auto-open "jcode-emacs-info-windows" (session))

(defvar jcode-emacs-transport 'stdio
  "Transport used for new session connections (see entry defcustom).")

(defvar jcode-emacs-sessions--cache nil
  "Most recent list of `SessionInfo' hash tables from `list_sessions'.")

(defun jcode-emacs-sessions--error-p (frame)
  "Return non-nil when reply FRAME is an error event."
  (and (hash-table-p frame)
       (equal (gethash "ev" frame) "error")))

(defun jcode-emacs-sessions--live-connection-p (conn)
  "Return non-nil when CONN can still be reused for requests.
Injected send-function connections (tests/custom transports) are treated
as live; real connections require a live process or `connecting'/`ready'."
  (and conn
       (or (jcode-emacs--connection-send-function conn)
           (let ((proc (jcode-emacs--connection-process conn)))
             (and proc (process-live-p proc)))
           (memq (jcode-emacs--connection-status conn) '(connecting ready)))))

(defun jcode-emacs-sessions--global-connection ()
  "Return the global bootstrap connection when it is still live."
  (let ((global (and (boundp 'jcode-emacs--connection)
                     (symbol-value 'jcode-emacs--connection))))
    (and (jcode-emacs-sessions--live-connection-p global) global)))

(defun jcode-emacs-sessions--raw-connection (source)
  "Resolve SOURCE to a connection without checking liveness, or nil."
  (cond
   ((null source)
    (let* ((session (jcode-emacs-session-current))
           (conn (and session (jcode-emacs--session-connection session))))
      (or conn (jcode-emacs-sessions--global-connection))))
   ((jcode-emacs--session-p source)
    (or (jcode-emacs--session-connection source)
        (jcode-emacs-sessions--global-connection)))
   ((jcode-emacs--connection-p source) source)
   (t (user-error "jcode-emacs: invalid connection source"))))

(defun jcode-emacs-sessions--connection (source)
  "Resolve SOURCE (connection, session, or nil) to a live connection."
  (let ((conn (jcode-emacs-sessions--raw-connection source)))
    (if (jcode-emacs-sessions--live-connection-p conn)
        conn
      (user-error "jcode-emacs: not connected"))))

(defun jcode-emacs-sessions--connection-owner (conn)
  "Return the session currently owning CONN, or nil."
  (or (and conn (jcode-emacs--connection-session conn))
      (cl-find-if (lambda (session)
                    (eq (jcode-emacs--session-connection session) conn))
                  (jcode-emacs-session-list))))

(defun jcode-emacs-sessions--custom-connection-p (conn)
  "Return non-nil when CONN is an injected/test send-function connection."
  (and conn (jcode-emacs--connection-send-function conn)))

(defun jcode-emacs-sessions--make-connection (owner-buffer)
  "Create a new bridge connection for one session."
  (jcode-emacs--connection-create
   :transport jcode-emacs-transport
   :owner-buffer owner-buffer
   :status 'connecting
   :event-handler (lambda (_conn ev frame)
                    (jcode-emacs-session-route-event ev frame))
   :status-callback
   (lambda (conn)
     (when (and (fboundp 'jcode-emacs--display-status)
                (memq (jcode-emacs--connection-status conn)
                      '(error disconnected)))
       (jcode-emacs--display-status conn)))))

(defun jcode-emacs-sessions--start-connection (conn)
  "Start CONN and send `hello'; return non-nil when started."
  (condition-case err
      (let ((started (jcode-emacs-transport-start conn)))
        (if (or started
                (jcode-emacs--connection-process conn)
                (jcode-emacs--connection-send-function conn))
            (progn (jcode-emacs-protocol-hello conn) t)
          nil))
    (error
     (setf (jcode-emacs--connection-status conn) 'disconnected
           (jcode-emacs--connection-last-error conn) (error-message-string err))
     (jcode-emacs-protocol--notify-status conn)
     nil)))

(defun jcode-emacs-sessions--when-ready (conn function)
  "Call FUNCTION with CONN when ready; injected send-function connections
are treated as immediately ready for tests/custom transports.  Dead real
connections are never queued (returns nil)."
  (if (jcode-emacs-sessions--custom-connection-p conn)
      (funcall function conn)
    (jcode-emacs-protocol-when-ready conn function)))

(defun jcode-emacs-sessions--dedicated-connection (session on-ready)
  "Call ON-READY with a connection dedicated to SESSION.
Reuses SESSION's own live connection when present; otherwise creates and
starts a fresh connection (one session, one connection per ADR-0004)."
  (let* ((existing (and session (jcode-emacs--session-connection session)))
         (owner (and existing (jcode-emacs-sessions--connection-owner existing))))
    (if (and existing
             (jcode-emacs-sessions--live-connection-p existing)
             (or (null owner) (eq owner session)))
        (progn
          (when session
            (setf (jcode-emacs--connection-session existing) session))
          (jcode-emacs-sessions--when-ready existing on-ready)
          existing)
      (let ((conn (jcode-emacs-sessions--make-connection
                   (and session (jcode-emacs--session-buffer session)))))
        (when session
          (setf (jcode-emacs--session-connection session) conn
                (jcode-emacs--connection-session conn) session))
        (if (jcode-emacs-sessions--start-connection conn)
            (progn
              ;; Keep the global handle on the active connection so a
              ;; session never runs beside a stale bootstrap bridge.
              (when (boundp 'jcode-emacs--connection)
                (set 'jcode-emacs--connection conn))
              (jcode-emacs-sessions--when-ready conn on-ready)
              conn)
          (when session
            (setf (jcode-emacs--session-connection session) existing))
          (setf (jcode-emacs--connection-session conn) nil)
          nil)))))

;;; Session info formatting

(defun jcode-emacs-sessions-display-title (info)
  "Return the display title for SessionInfo INFO.
Falls back to `working_dir' and then to \"未命名\"."
  (let* ((title (and (hash-table-p info) (gethash "title" info)))
         (dir (and (hash-table-p info) (gethash "working_dir" info))))
    (cond
     ((and (stringp title) (not (string-empty-p title))) title)
     ((and (stringp dir) (not (string-empty-p dir))) dir)
     (t "未命名"))))

(defun jcode-emacs-sessions--format-time (ms)
  "Format epoch milliseconds MS as a short local date-time string."
  (when (numberp ms)
    (condition-case nil
        (format-time-string "%Y-%m-%d %H:%M"
                            (seconds-to-time (/ ms 1000.0)))
      (error ""))))

(defun jcode-emacs-sessions-format-candidate (info)
  "Return the completion candidate string for SessionInfo INFO."
  (let* ((title (jcode-emacs-sessions-display-title info))
         (dir (and (hash-table-p info) (gethash "working_dir" info)))
         (saved (and (hash-table-p info) (eq (gethash "saved" info) t)))
         (archived (and (hash-table-p info)
                        (eq (gethash "archived" info) t)))
         (ms (or (and (hash-table-p info) (gethash "updated_at_ms" info))
                 (and (hash-table-p info) (gethash "last_active_at_ms" info))))
         (time (or (jcode-emacs-sessions--format-time ms) ""))
         (flags (concat (if saved " [saved]" "")
                        (if archived " [archived]" "")))
         (dir-part (if (and (stringp dir)
                            (not (string-empty-p dir)))
                       (format " — %s" dir)
                     "")))
    (concat title flags dir-part
            (if (string-empty-p time) "" (format " · %s" time)))))

(defun jcode-emacs-sessions-visible (infos &optional include-archived)
  "Return INFOS sorted for display, hiding archived unless INCLUDE-ARCHIVED.
Saved sessions sort first, then most recently updated."
  (let ((visible
         (cl-remove-if
          (lambda (info)
            (and (not include-archived)
                 (hash-table-p info)
                 (eq (gethash "archived" info) t)))
          (append infos nil))))
    (sort (copy-sequence visible)
          (lambda (a b)
            (let ((sa (if (eq (gethash "saved" a) t) 1 0))
                  (sb (if (eq (gethash "saved" b) t) 1 0))
                  (ta (or (gethash "updated_at_ms" a) 0))
                  (tb (or (gethash "updated_at_ms" b) 0)))
              (or (> sa sb)
                  (and (= sa sb) (> ta tb))))))))

(defun jcode-emacs-sessions-candidates (&optional include-archived)
  "Return an alist of (DISPLAY . SessionInfo) from the session cache."
  (let* ((infos (jcode-emacs-sessions-visible
                 jcode-emacs-sessions--cache include-archived))
         (displays (mapcar #'jcode-emacs-sessions-format-candidate infos))
         (seen (make-hash-table :test 'equal))
         result)
    ;; Make duplicate display strings unique by appending the session id.
    (cl-mapc
     (lambda (info display)
       (let* ((count (gethash display seen 0))
              (unique (if (> count 0)
                          (format "%s [#%s]"
                                  display
                                  (or (gethash "session_id" info) "?"))
                        display)))
         (puthash display (1+ count) seen)
         (push (cons unique info) result)))
     infos displays)
    (nreverse result)))

(defun jcode-emacs-sessions-handle-sessions (frame)
  "Store the `sessions' snapshot FRAME in the cache and return the list."
  (let ((infos (append (and (hash-table-p frame)
                            (gethash "sessions" frame))
                       nil)))
    (setq jcode-emacs-sessions--cache infos)
    ;; Update metadata of already registered sessions.
    (dolist (info infos)
      (when (hash-table-p info)
        (let* ((id (gethash "session_id" info))
               (session (and (stringp id) (jcode-emacs-session-get id))))
          (when session
            (jcode-emacs-sessions-apply-info session info)))))
    infos))

(defun jcode-emacs-sessions--pick-from-cache (&optional include-archived prompt)
  "Pick a SessionInfo from the cached session list.
INCLUDE-ARCHIVED includes archived sessions; PROMPT overrides the prompt."
  (let* ((candidates (jcode-emacs-sessions-candidates include-archived))
         (choice (when candidates
                   (completing-read (or prompt "Session: ")
                                    candidates nil t))))
    (when (and (stringp choice) (not (string-empty-p choice)))
      (or (cdr (assoc choice candidates))
          (let ((by-id (cl-find-if
                        (lambda (info)
                          (equal (gethash "session_id" (cdr info)) choice))
                        candidates)))
            (and by-id (cdr by-id)))))))

;;; Buffers and event binding

(defun jcode-emacs-sessions--ensure-buffers (session)
  "Ensure SESSION has live transcript and input buffers."
  (unless (buffer-live-p (jcode-emacs--session-buffer session))
    (jcode-emacs-chat-mode--open-buffer session))
  (unless (buffer-live-p (jcode-emacs--session-input-buffer session))
    (jcode-emacs-input-open session))
  session)

(defun jcode-emacs-sessions-apply-info (session info)
  "Apply SessionInfo INFO metadata to SESSION."
  (when (hash-table-p info)
    (let ((title (gethash "title" info))
          ;; `SessionInfo' has no `display_title' field; compute the
          ;; display title from title/working_dir per EVENT-MAPPING.
          (display (jcode-emacs-sessions-display-title info))
          (dir (gethash "working_dir" info))
          (saved (gethash "saved" info))
          (archived (gethash "archived" info)))
      (setf (jcode-emacs--session-title session) title
            (jcode-emacs--session-display-title session) display
            (jcode-emacs--session-saved session) (eq saved t)
            (jcode-emacs--session-archived session) (eq archived t))
      (when (and (stringp dir) (not (string-empty-p dir)))
        (setf (jcode-emacs--session-working-dir session) dir)
        (unless (file-directory-p dir)
          (message "jcode-emacs: session working directory does not exist: %s"
                   dir))
        (let ((chat (jcode-emacs--session-buffer session))
              (input (jcode-emacs--session-input-buffer session)))
          (when (buffer-live-p chat)
            (with-current-buffer chat
              (setq-local default-directory dir)))
          (when (buffer-live-p input)
            (with-current-buffer input
              (setq-local default-directory dir)))))
      (let ((chat (jcode-emacs--session-buffer session)))
        (when (buffer-live-p chat)
          (with-current-buffer chat
            (let ((name (jcode-emacs-chat-mode--buffer-name session)))
              (unless (equal (buffer-name) name)
                (rename-buffer name t))))))
      (jcode-emacs-render-refresh-header session))))

(defun jcode-emacs-sessions-handle-attached (frame &optional conn)
  "Bind the session in `attached'/`session_forked' reply FRAME on CONN.
Creates missing session state/buffers and returns the session."
  (let* ((info (and (hash-table-p frame) (gethash "session" frame)))
         (id (and (hash-table-p info) (gethash "session_id" info))))
    (when (and (stringp id) (not (string-empty-p id)))
      (let* ((existing (jcode-emacs-session-get id))
             (session (or existing (jcode-emacs-session-create id))))
        (jcode-emacs-session--close-others session)
        (when conn
          (let ((current (jcode-emacs--session-connection session)))
            (when (or (null current)
                      (not (jcode-emacs-sessions--live-connection-p current)))
              (setf (jcode-emacs--session-connection session) conn)))
          (let ((owner (jcode-emacs--connection-session conn)))
            (when (or (null owner)
                      (eq owner session)
                      (not (jcode-emacs-sessions--live-connection-p owner)))
              (setf (jcode-emacs--connection-session conn) session))))
        (jcode-emacs-sessions--ensure-buffers session)
        (jcode-emacs-sessions-apply-info session info)
        session))))

(defun jcode-emacs-sessions-handle-renamed (frame)
  "Handle `session_renamed' FRAME: update title, buffer name, header."
  (let* ((id (and (hash-table-p frame) (gethash "session_id" frame)))
         (session (and (stringp id) (jcode-emacs-session-get id))))
    (when session
      (let* ((title (gethash "title" frame))
             (display (or (gethash "display_title" frame)
                          title
                          "")))
        (setf (jcode-emacs--session-title session) title
              (jcode-emacs--session-display-title session) display)
        (when (and (stringp display) (not (string-empty-p display)))
          (let ((buf (jcode-emacs--session-buffer session)))
            (when (buffer-live-p buf)
              (with-current-buffer buf
                (let ((name (jcode-emacs-chat-mode--buffer-name session)))
                  (unless (equal (buffer-name) name)
                    (rename-buffer name t)))))))
        (jcode-emacs-render-refresh-header session))
      session)))

(defun jcode-emacs-input-window--target-height (total)
  "Return the desired input-window height for a split of TOTAL lines."
  (let* ((setting (if (boundp 'jcode-emacs-input-window-height)
                      jcode-emacs-input-window-height
                    0.2))
         (raw (cond
               ((floatp setting) (round (* setting total)))
               ((integerp setting) setting)
               (t 4)))
         (min-height (max 1 window-min-height))
         ;; Leave at least `window-min-height' lines for the transcript.
         (max-height (max min-height (- total min-height))))
    (max min-height (min raw max-height))))

(defun jcode-emacs-sessions--show-input-below (input)
  "Display INPUT below the selected window using the configured height.
`jcode-emacs-input-window-height' is a fraction or line count; the
input height is clamped to `window-min-height'.  Returns the input
window.  If the frame is too small to split, show INPUT in the selected
window instead of signaling an error."
  (condition-case nil
      (let* ((total (window-total-height (selected-window)))
             (target (jcode-emacs-input-window--target-height total))
             (top-size (- total target))
             (win (split-window-below top-size)))
        (set-window-buffer win input)
        (select-window win)
        (with-current-buffer input
          (goto-char (point-max)))
        win)
    (error
     (set-window-buffer (selected-window) input)
     (with-current-buffer input
       (goto-char (point-max)))
     (selected-window))))

(defun jcode-emacs-sessions-show (session)
  "Show SESSION's transcript and input buffers and return transcript.
In interactive use the window layout is collapsed to the transcript
above and the input buffer below with focus in the input buffer, reusing
windows so repeated/multi-session shows never accumulate splits.  In
batch mode only returns the buffer without changing windows."
  (let ((buf (jcode-emacs--session-buffer session))
        (input (jcode-emacs--session-input-buffer session)))
    (when (buffer-live-p buf)
      (unless noninteractive
        ;; Collapse existing splits first: repeated show or opening a
        ;; third session must not keep adding windows.
        (condition-case nil
            (delete-other-windows)
          (error nil))
        (set-window-buffer (selected-window) buf)
        (when (buffer-live-p input)
          (jcode-emacs-sessions--show-input-below input))
        (when (fboundp 'jcode-emacs-info-auto-open)
          (jcode-emacs-info-auto-open session)))
      buf)))

;;; Requests and replies

(defun jcode-emacs-sessions-request-history (session)
  "Request `get_history' for SESSION and render the reply."
  (let ((conn (jcode-emacs--session-connection session)))
    (when (jcode-emacs-session--connection-live-p conn)
      (jcode-emacs-protocol-request
       conn "get_history"
       (list (cons "session_id" (jcode-emacs--session-id session)))
       (lambda (frame)
         (cond
          ((jcode-emacs-sessions--error-p frame)
           (jcode-emacs-render-insert-status
            session
            (format "history error: %s" (gethash "message" frame))
            'error))
          ((and (hash-table-p frame)
                (equal (gethash "ev" frame) "history"))
           (jcode-emacs-render-history session (gethash "messages" frame)))))
       15))))

(defun jcode-emacs-sessions-list (source &optional include-archived callback)
  "Send `list_sessions' on SOURCE, updating the cache.
INCLUDE-ARCHIVED asks for archived sessions too.  CALLBACK receives the
list of SessionInfo hash tables."
  (let ((conn (jcode-emacs-sessions--connection source)))
    (jcode-emacs-protocol-request
     conn "list_sessions"
     (when include-archived (list (cons "include_archived" t)))
     (lambda (frame)
       (cond
        ((jcode-emacs-sessions--error-p frame)
         (when callback (funcall callback nil)))
        ((and (hash-table-p frame)
              (equal (gethash "ev" frame) "sessions"))
         (let ((infos (jcode-emacs-sessions-handle-sessions frame)))
           (when callback (funcall callback infos))))))
     15)))

(defun jcode-emacs-sessions--picker-with-connection (conn include)
  "Run the `list_sessions' picker over live CONN and attach the choice."
  (jcode-emacs-sessions-list
   conn include
   (lambda (_infos)
     (let ((info (jcode-emacs-sessions--pick-from-cache include)))
       (when info
         (let ((id (gethash "session_id" info)))
           (when (and (stringp id) (not (string-empty-p id)))
             (jcode-emacs-sessions-attach conn id))))))))

(defun jcode-emacs-session-picker (&optional source include-archived)
  "List sessions with `list_sessions' and attach to the chosen one.
With prefix arg (or INCLUDE-ARCHIVED) archived sessions are listed too.
If SOURCE has no live connection (e.g. after killing the last buffer),
a fresh bootstrap connection is created automatically."
  (interactive)
  (let* ((include (if (called-interactively-p 'any)
                      current-prefix-arg
                    include-archived))
         (raw (ignore-errors (jcode-emacs-sessions--raw-connection source)))
         (conn (and raw (jcode-emacs-sessions--live-connection-p raw) raw)))
    (if conn
        (progn
          (jcode-emacs-sessions--picker-with-connection conn include)
          conn)
      (let ((new (jcode-emacs-sessions--make-connection nil)))
        (when (jcode-emacs-sessions--start-connection new)
          (when (boundp 'jcode-emacs--connection)
            (set 'jcode-emacs--connection new))
          (jcode-emacs-sessions--when-ready
           new (lambda (c) (jcode-emacs-sessions--picker-with-connection c include)))
          new)))))

(defun jcode-emacs-sessions-open (info-or-id &optional source)
  "Open (or reuse) the local transcript buffer for a session.
INFO-OR-ID is a SessionInfo hash table or a session id string.  SOURCE
may name the connection to associate when the session is new.  Opening
an already-open session reuses its live buffer without sending any
request; opening after its buffer was killed recreates the buffer."
  (let* ((id (cond
              ((jcode-emacs--session-p info-or-id)
               (jcode-emacs--session-id info-or-id))
              ((hash-table-p info-or-id) (gethash "session_id" info-or-id))
              ((stringp info-or-id) info-or-id)
              (t nil)))
         (session (cond
                   ((jcode-emacs--session-p info-or-id) info-or-id)
                   ((and (stringp id) (jcode-emacs-session-get id)))
                   (t nil))))
    (jcode-emacs-session--close-others session)
    (unless session
      (setq session (jcode-emacs-session-create id)))
    (when source
      (let* ((conn (ignore-errors (jcode-emacs-sessions--connection source)))
             (owner (and conn (jcode-emacs-sessions--connection-owner conn))))
        (when (and conn (not (jcode-emacs--session-connection session))
                   (or (null owner)
                       (eq owner session)
                       (jcode-emacs-sessions--custom-connection-p conn)))
          (setf (jcode-emacs--session-connection session) conn)
          (unless owner
            (setf (jcode-emacs--connection-session conn) session)))))
    (jcode-emacs-session-register session)
    (jcode-emacs-sessions--ensure-buffers session)
    (when (hash-table-p info-or-id)
      (jcode-emacs-sessions-apply-info session info-or-id))
    (jcode-emacs-sessions-show session)
    session))

(defun jcode-emacs-sessions--send-attach (conn session-id)
  "Send `attach_session' for SESSION-ID on CONN and handle the reply."
  (jcode-emacs-protocol-request
   conn "attach_session"
   (list (cons "session_id" session-id))
   (lambda (frame)
     (cond
      ((jcode-emacs-sessions--error-p frame)
       (let ((session (jcode-emacs-session-get session-id)))
         (if session
             (jcode-emacs-render-insert-status
              session
              (format "attach error: %s" (gethash "message" frame))
              'error)
           (message "jcode-emacs: attach failed: %s"
                    (gethash "message" frame)))))
      ((and (hash-table-p frame)
            (equal (gethash "ev" frame) "attached"))
       (let ((session (jcode-emacs-sessions-handle-attached frame conn)))
         (when session
           (jcode-emacs-sessions-request-history session)
           (jcode-emacs-sessions-show session))))))
   15))

(defun jcode-emacs-sessions-attach (source session-id)
  "Send `attach_session' for SESSION-ID on a session-dedicated connection.
On reply, bind/reuse the session buffer, fetch history and show it.
When SOURCE is a connection already bound to another session, a fresh
connection is created for SESSION-ID (ADR-0004)."
  (let* ((session (jcode-emacs-session-get session-id))
         (_ (jcode-emacs-session--close-others session))
         (raw-source (ignore-errors (jcode-emacs-sessions--raw-connection source)))
         (source-conn (and raw-source
                           (jcode-emacs-sessions--live-connection-p raw-source)
                           raw-source))
         (source-owner (and source-conn (jcode-emacs-sessions--connection-owner source-conn)))
         (existing (and session (jcode-emacs--session-connection session)))
         (existing-owner (and existing (jcode-emacs-sessions--connection-owner existing)))
         (reuse-existing (and existing
                              (jcode-emacs-sessions--live-connection-p existing)
                              (or (null existing-owner)
                                  (eq existing-owner session))))
         (reuse-source (and (not reuse-existing)
                            source-conn
                            (or (null source-owner)
                                (eq source-owner session)
                                (jcode-emacs-sessions--custom-connection-p source-conn)))))
    (cond
     (reuse-existing
      (when session
        (setf (jcode-emacs--connection-session existing) session))
      (jcode-emacs-sessions--when-ready
       existing
       (lambda (conn) (jcode-emacs-sessions--send-attach conn session-id)))
      existing)
     (reuse-source
      (when session
        (setf (jcode-emacs--session-connection session) source-conn
              (jcode-emacs--connection-session source-conn) session))
      (jcode-emacs-sessions--when-ready
       source-conn
       (lambda (conn) (jcode-emacs-sessions--send-attach conn session-id)))
      source-conn)
     (t
      (jcode-emacs-sessions--dedicated-connection
       session
       (lambda (conn) (jcode-emacs-sessions--send-attach conn session-id)))))))

(defun jcode-emacs-sessions--send-create (conn params)
  "Send `create_session' with PARAMS on CONN and bind the new session."
  (jcode-emacs-protocol-request
   conn "create_session" params
   (lambda (frame)
     (cond
      ((jcode-emacs-sessions--error-p frame)
       (message "jcode-emacs: create_session failed: %s"
                (gethash "message" frame)))
      ((and (hash-table-p frame)
            (equal (gethash "ev" frame) "attached"))
       (let ((session (jcode-emacs-sessions-handle-attached frame conn)))
         (when session
           ;; Only a successful `create_session' reply marks this session
           ;; as created by this client; attach/fork must not set this.
           (setf (jcode-emacs--session-created-by-client session) t)
           ;; Keep the connection's recorded directory in sync with the
           ;; session it now serves, including /new and picker paths.
           (let ((dir (jcode-emacs--session-working-dir session)))
             (when (and (stringp dir) (not (string-empty-p dir)))
               (setf (jcode-emacs--connection-working-dir conn)
                     (file-name-as-directory (expand-file-name dir)))))
           (jcode-emacs-sessions-request-history session)
           (jcode-emacs-sessions-show session))))))
   15))

(defun jcode-emacs-sessions-create (source &optional working-dir)
  "Send `create_session' on a connection dedicated to the new session.
SOURCE may be a connection/session/nil.  If SOURCE's connection already
serves another session, a fresh connection is created and `hello' runs
before `create_session'."
  (let* ((raw (ignore-errors (jcode-emacs-sessions--raw-connection source)))
         (_ (jcode-emacs-session--close-others nil))
         (source-conn (and raw
                           (jcode-emacs-sessions--live-connection-p raw)
                           raw))
         (owner (and source-conn (jcode-emacs-sessions--connection-owner source-conn)))
         (reuse (and source-conn
                     (or (null owner)
                         (jcode-emacs-sessions--custom-connection-p source-conn))))
         (params nil))
    (when (and (stringp working-dir) (not (string-empty-p working-dir)))
      ;; `default-directory' and `read-directory-name' may abbreviate paths
      ;; under $HOME as "~/..."; the daemon requires an absolute path.
      (setq params (list (cons "working_dir"
                               (file-name-as-directory
                                (expand-file-name working-dir))))))
    (cond
     (reuse
      (jcode-emacs-sessions--when-ready
       source-conn
       (lambda (conn) (jcode-emacs-sessions--send-create conn params))))
     (t
      (let ((conn (jcode-emacs-sessions--make-connection nil)))
        (when (jcode-emacs-sessions--start-connection conn)
          (when (boundp 'jcode-emacs--connection)
            (set 'jcode-emacs--connection conn))
          (jcode-emacs-sessions--when-ready
           conn
           (lambda (c) (jcode-emacs-sessions--send-create c params)))))))))

(defun jcode-emacs-sessions--handle-forked (frame conn)
  "Bind the session in `session_forked' FRAME.
Reuses CONN for custom/test transports; for real connections a fresh
connection is dedicated to the forked session."
  (let* ((info (and (hash-table-p frame) (gethash "session" frame)))
         (id (and (hash-table-p info) (gethash "session_id" info)))
         (target (and (stringp id) (jcode-emacs-session-get id))))
    (jcode-emacs-session--close-others target)
    (if (and (stringp id)
             (or (jcode-emacs-sessions--custom-connection-p conn)
                 (and (jcode-emacs-sessions--live-connection-p conn)
                      (null (jcode-emacs-sessions--connection-owner conn)))))
        (let ((session (jcode-emacs-sessions-handle-attached frame conn)))
          (when session
            (jcode-emacs-sessions-request-history session)
            (jcode-emacs-sessions-show session))
          session)
      (when (and (stringp id) (not (string-empty-p id)))
        (let* ((existing (jcode-emacs-session-get id))
               (session (or existing (jcode-emacs-session-create id))))
          (jcode-emacs-sessions--ensure-buffers session)
          (jcode-emacs-sessions-apply-info session info)
          (jcode-emacs-sessions--dedicated-connection
           session
           (lambda (new-conn)
             (jcode-emacs-sessions--send-attach new-conn id)))
          session)))))

(defun jcode-emacs-sessions-fork (source session-id &optional kind)
  "Send `fork_session' (or `transfer_session' when KIND is `transfer')."
  (let* ((conn (jcode-emacs-sessions--connection source))
         (req (if (eq kind 'transfer) "transfer_session" "fork_session")))
    (jcode-emacs-protocol-request
     conn req
     (list (cons "session_id" session-id))
     (lambda (frame)
       (cond
        ((jcode-emacs-sessions--error-p frame)
         (message "jcode-emacs: %s failed: %s"
                  req (gethash "message" frame)))
        ((and (hash-table-p frame)
              (equal (gethash "ev" frame) "session_forked"))
         (jcode-emacs-sessions--handle-forked frame conn))))
     15)))

(defun jcode-emacs-sessions--update-cache-flag (session-id key value)
  "Update archived/other flag KEY to VALUE in cached SessionInfo."
  (dolist (info jcode-emacs-sessions--cache)
    (when (and (hash-table-p info)
               (equal (gethash "session_id" info) session-id))
      (puthash key value info))))

(defun jcode-emacs-sessions-archive (source session-id)
  "Send `archive_session' for SESSION-ID on SOURCE."
  (let ((conn (jcode-emacs-sessions--connection source)))
    (jcode-emacs-protocol-request
     conn "archive_session"
     (list (cons "session_id" session-id))
     (lambda (frame)
       (cond
        ((jcode-emacs-sessions--error-p frame)
         (let ((session (jcode-emacs-session-get session-id)))
           (when session
             (jcode-emacs-render-insert-status
              session
              (format "archive error: %s" (gethash "message" frame))
              'error))))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "ok"))
         (let ((session (jcode-emacs-session-get session-id)))
           (when session
             (setf (jcode-emacs--session-archived session) t)))
         (jcode-emacs-sessions--update-cache-flag session-id "archived" t))))
     15)))

(defun jcode-emacs-sessions-restore (source session-id)
  "Send `restore_session' for SESSION-ID on SOURCE."
  (let ((conn (jcode-emacs-sessions--connection source)))
    (jcode-emacs-protocol-request
     conn "restore_session"
     (list (cons "session_id" session-id))
     (lambda (frame)
       (cond
        ((jcode-emacs-sessions--error-p frame)
         (let ((session (jcode-emacs-session-get session-id)))
           (when session
             (jcode-emacs-render-insert-status
              session
              (format "restore error: %s" (gethash "message" frame))
              'error))))
        ((and (hash-table-p frame) (equal (gethash "ev" frame) "ok"))
         (let ((session (jcode-emacs-session-get session-id)))
           (when session
             (setf (jcode-emacs--session-archived session) nil)))
         (jcode-emacs-sessions--update-cache-flag session-id "archived" :false))))
     15)))

(defun jcode-emacs-sessions-rename (source session-id &optional title)
  "Send `rename_session' for SESSION-ID on SOURCE.
A non-empty TITLE sets the title; nil or an empty string clears it so
the daemon restores the generated title."
  (let* ((conn (jcode-emacs-sessions--connection source))
         (params (list (cons "session_id" session-id))))
    (when (and (stringp title) (not (string-empty-p title)))
      (setq params (append params (list (cons "title" title)))))
    (jcode-emacs-protocol-request
     conn "rename_session" params
     (lambda (frame)
       (when (jcode-emacs-sessions--error-p frame)
         (let ((session (jcode-emacs-session-get session-id)))
           (when session
             (jcode-emacs-render-insert-status
              session
              (format "rename error: %s" (gethash "message" frame))
              'error)))))
     15)))

;;; Interactive session commands

(defun jcode-emacs-new-session (&optional source working-dir)
  "Create and attach a new session.
WORKING-DIR defaults to `jcode-emacs-working-directory' when non-nil,
then to `default-directory'.  When SOURCE has no live connection,
`sessions-create' starts a fresh one."
  (interactive)
  (let* ((source (or source (jcode-emacs-session-current)))
         (default-dir (or (bound-and-true-p jcode-emacs-working-directory)
                          default-directory))
         (dir (or working-dir
                  (if (and (called-interactively-p 'any) current-prefix-arg)
                      (read-directory-name "Working directory: "
                                           default-dir)
                    default-dir))))
    (jcode-emacs-sessions-create source dir)))

(defun jcode-emacs-set-working-directory (&optional directory)
  "Switch to a new session in DIRECTORY, replacing the current session.
Interactively prompts with `read-directory-name' defaulting to the
current session's working directory (or `default-directory'), with
`mustmatch' non-nil.  The harness API cannot change an existing session's
working directory, so a different directory creates a new session and
the single-session model closes the old one.  Choosing the current
directory only reports that it is already active."
  (interactive)
  (let* ((session (jcode-emacs-session-current))
         (current (and session (jcode-emacs--session-working-dir session)))
         (default-dir
          (if (and (stringp current) (not (string-empty-p current)))
              (file-name-as-directory (expand-file-name current))
            (file-name-as-directory (expand-file-name default-directory))))
         (chosen (or directory
                     (if (called-interactively-p 'any)
                         (read-directory-name "Working directory: "
                                              default-dir nil t)
                       (user-error "jcode-emacs: working directory required"))))
         (dir (file-name-as-directory (expand-file-name chosen))))
    (unless (file-directory-p dir)
      (user-error "Working directory does not exist or is not a directory: %s"
                  dir))
    (if (and (stringp current)
             (equal dir
                    (file-name-as-directory (expand-file-name current))))
        (progn
          (message "jcode-emacs: already using working directory %s" dir)
          dir)
      (jcode-emacs-new-session session dir)
      dir)))

(defun jcode-emacs-fork-session (&optional source session-id)
  "Fork SESSION-ID (default: current session) into a new session."
  (interactive)
  (let* ((conn (and (jcode-emacs--connection-p source) source))
         (session (or (and (jcode-emacs--session-p source) source)
                      (and (null conn) (jcode-emacs-session-current))))
         (source (or conn session))
         (id (or session-id
                 (and session (jcode-emacs--session-id session)))))
    (unless id (user-error "jcode-emacs: no session to fork"))
    (jcode-emacs-sessions-fork source id 'fork)))

(defun jcode-emacs-transfer-session (&optional source session-id)
  "Transfer SESSION-ID (default: current session) into a fresh session."
  (interactive)
  (let* ((conn (and (jcode-emacs--connection-p source) source))
         (session (or (and (jcode-emacs--session-p source) source)
                      (and (null conn) (jcode-emacs-session-current))))
         (source (or conn session))
         (id (or session-id
                 (and session (jcode-emacs--session-id session)))))
    (unless id (user-error "jcode-emacs: no session to transfer"))
    (jcode-emacs-sessions-fork source id 'transfer)))

(defun jcode-emacs-archive-session (&optional source session-id)
  "Archive SESSION-ID (default: current session) through the daemon."
  (interactive)
  (let* ((conn (and (jcode-emacs--connection-p source) source))
         (session (or (and (jcode-emacs--session-p source) source)
                      (and (null conn) (jcode-emacs-session-current))))
         (source (or conn session))
         (id (or session-id
                 (and session (jcode-emacs--session-id session)))))
    (unless id (user-error "jcode-emacs: no session to archive"))
    (jcode-emacs-sessions-archive source id)))

(defun jcode-emacs-restore-session (&optional source session-id)
  "Restore archived SESSION-ID (default: current session)."
  (interactive)
  (let* ((conn (and (jcode-emacs--connection-p source) source))
         (session (or (and (jcode-emacs--session-p source) source)
                      (and (null conn) (jcode-emacs-session-current))))
         (source (or conn session))
         (id (or session-id
                 (and session (jcode-emacs--session-id session)))))
    (unless id (user-error "jcode-emacs: no session to restore"))
    (jcode-emacs-sessions-restore source id)))

(defun jcode-emacs-rename-session (&optional source session-id title)
  "Rename SESSION-ID (default: current session) to TITLE.
Interactively prompts with the current display title as initial input."
  (interactive)
  (let* ((conn (and (jcode-emacs--connection-p source) source))
         (session (or (and (jcode-emacs--session-p source) source)
                      (and (null conn) (jcode-emacs-session-current))))
         (source (or conn session))
         (id (or session-id
                 (and session (jcode-emacs--session-id session))))
         (title (or title
                    (and (called-interactively-p 'any)
                         (read-string "New title (empty clears): "
                                      (or (and session
                                               (jcode-emacs--session-display-title
                                                session))
                                          ""))))))
    (unless id (user-error "jcode-emacs: no session to rename"))
    (jcode-emacs-sessions-rename source id title)))

(defun jcode-emacs-sessions-reconnect (&optional session)
  "Reconnect SESSION's bridge connection and re-attach the session."
  (interactive)
  (let* ((session (or (and (jcode-emacs--session-p session) session)
                      (jcode-emacs-session-current)))
         (conn (or (and session (jcode-emacs--session-connection session))
                   (and (boundp 'jcode-emacs--connection)
                        jcode-emacs--connection))))
    (unless conn
      (user-error "jcode-emacs: not connected; run M-x jcode-emacs first"))
    (jcode-emacs-transport-stop conn)
    (setf (jcode-emacs--connection-fatal conn) nil
          (jcode-emacs--connection-last-error conn) nil
          (jcode-emacs--connection-reconnect-attempts conn) 0
          (jcode-emacs--connection-reconnect-disabled conn) nil)
    (when (jcode-emacs-transport-start conn)
      (jcode-emacs-protocol-hello
       conn
       (lambda (_frame)
         (when session
           (jcode-emacs-sessions-attach conn (jcode-emacs--session-id session))))))
    conn))

(provide 'jcode-emacs-sessions)

;;; jcode-emacs-sessions.el ends here
