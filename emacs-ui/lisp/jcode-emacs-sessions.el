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

(defvar jcode-emacs-sessions--cache nil
  "Most recent list of `SessionInfo' hash tables from `list_sessions'.")

(defun jcode-emacs-sessions--error-p (frame)
  "Return non-nil when reply FRAME is an error event."
  (and (hash-table-p frame)
       (equal (gethash "ev" frame) "error")))

(defun jcode-emacs-sessions--connection (source)
  "Resolve SOURCE (connection, session, or nil) to a connection."
  (cond
   ((null source)
    (let* ((session (jcode-emacs-session-current))
           (conn (and session (jcode-emacs--session-connection session))))
      (or conn
          (and (boundp 'jcode-emacs--connection) jcode-emacs--connection)
          (user-error "jcode-emacs: not connected"))))
   ((jcode-emacs--session-p source)
    (or (jcode-emacs--session-connection source)
        (and (boundp 'jcode-emacs--connection) jcode-emacs--connection)
        (user-error "jcode-emacs: session has no connection")))
   ((jcode-emacs--connection-p source) source)
   (t (user-error "jcode-emacs: invalid connection source"))))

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
                            (not (string-empty-p dir))
                            (not (equal dir title)))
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
          (display (or (gethash "display_title" info)
                       (jcode-emacs-sessions-display-title info)))
          (dir (gethash "working_dir" info))
          (saved (gethash "saved" info))
          (archived (gethash "archived" info)))
      (setf (jcode-emacs--session-title session) title
            (jcode-emacs--session-display-title session) display
            (jcode-emacs--session-saved session) (eq saved t)
            (jcode-emacs--session-archived session) (eq archived t))
      (when (and (stringp dir) (not (string-empty-p dir)))
        (setf (jcode-emacs--session-working-dir session) dir)
        (let ((chat (jcode-emacs--session-buffer session))
              (input (jcode-emacs--session-input-buffer session)))
          (when (buffer-live-p chat)
            (with-current-buffer chat
              (setq-local default-directory dir)))
          (when (buffer-live-p input)
            (with-current-buffer input
              (setq-local default-directory dir)))))
      (jcode-emacs-render-refresh-header session))))

(defun jcode-emacs-sessions-handle-attached (frame &optional conn)
  "Bind the session in `attached'/`session_forked' reply FRAME on CONN.
Creates missing session state/buffers and returns the session."
  (let* ((info (and (hash-table-p frame) (gethash "session" frame)))
         (id (and (hash-table-p info) (gethash "session_id" info))))
    (when (and (stringp id) (not (string-empty-p id)))
      (let* ((existing (jcode-emacs-session-get id))
             (session (or existing (jcode-emacs-session-create id))))
        (when (and conn (not (jcode-emacs--session-connection session)))
          (setf (jcode-emacs--session-connection session) conn))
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
                (let ((name (format "*jcode-emacs:%s:%s*"
                                    (jcode-emacs--session-id session)
                                    (string-trim
                                     (replace-regexp-in-string
                                      "[\n\r\t]+" " " display)))))
                  (unless (equal (buffer-name) name)
                    (rename-buffer name t)))))))
        (jcode-emacs-render-refresh-header session))
      session)))

(defun jcode-emacs-sessions-show (session)
  "Show SESSION's transcript buffer and return it.
In batch mode only returns the buffer without changing windows."
  (let ((buf (jcode-emacs--session-buffer session)))
    (when (buffer-live-p buf)
      (unless noninteractive
        (pop-to-buffer buf))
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

(defun jcode-emacs-session-picker (&optional source include-archived)
  "List sessions with `list_sessions' and attach to the chosen one.
With prefix arg (or INCLUDE-ARCHIVED) archived sessions are listed too."
  (interactive)
  (let* ((include (if (called-interactively-p 'any)
                      current-prefix-arg
                    include-archived))
         (conn (jcode-emacs-sessions--connection source)))
    (jcode-emacs-sessions-list
     conn include
     (lambda (_infos)
       (let ((info (jcode-emacs-sessions--pick-from-cache include)))
         (when info
           (let ((id (gethash "session_id" info)))
             (when (and (stringp id) (not (string-empty-p id)))
               (jcode-emacs-sessions-attach conn id)))))))
    conn))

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
    (unless session
      (setq session (jcode-emacs-session-create id)))
    (when source
      (let ((conn (ignore-errors (jcode-emacs-sessions--connection source))))
        (when (and conn (not (jcode-emacs--session-connection session)))
          (setf (jcode-emacs--session-connection session) conn))))
    (jcode-emacs-sessions--ensure-buffers session)
    (when (hash-table-p info-or-id)
      (jcode-emacs-sessions-apply-info session info-or-id))
    (jcode-emacs-sessions-show session)
    session))

(defun jcode-emacs-sessions-attach (source session-id)
  "Send `attach_session' for SESSION-ID on SOURCE.
On reply, bind/reuse the session buffer, fetch history and show it."
  (let ((conn (jcode-emacs-sessions--connection source)))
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
     15)))

(defun jcode-emacs-sessions-create (source &optional working-dir)
  "Send `create_session' on SOURCE, optionally in WORKING-DIR."
  (let ((conn (jcode-emacs-sessions--connection source))
        (params nil))
    (when (and (stringp working-dir) (not (string-empty-p working-dir)))
      (setq params (list (cons "working_dir" working-dir))))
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
             (jcode-emacs-sessions-request-history session)
             (jcode-emacs-sessions-show session))))))
     15)))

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
         (let ((session (jcode-emacs-sessions-handle-attached frame conn)))
           (when session
             (jcode-emacs-sessions-request-history session)
             (jcode-emacs-sessions-show session))))))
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
  "Create and attach a new session, defaulting to `default-directory'."
  (interactive)
  (let* ((source (or source (jcode-emacs-session-current)))
         (conn (jcode-emacs-sessions--connection source))
         (dir (or working-dir
                  (if (and (called-interactively-p 'any) current-prefix-arg)
                      (read-directory-name "Working directory: "
                                           default-directory)
                    default-directory))))
    (jcode-emacs-sessions-create conn dir)))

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
          (jcode-emacs--connection-last-error conn) nil)
    (jcode-emacs-transport-start conn)
    (jcode-emacs-protocol-hello
     conn
     (lambda (_frame)
       (when session
         (jcode-emacs-sessions-attach conn (jcode-emacs--session-id session)))))
    conn))

(provide 'jcode-emacs-sessions)

;;; jcode-emacs-sessions.el ends here
