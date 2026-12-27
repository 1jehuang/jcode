;;; jcode-emacs-transport.el --- stdio/socket transport for jcode-emacs -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; Transport layer for the jcode harness API v1.  Spawns
;; `jcode api-bridge --stdio' as a subprocess (default) or optionally
;; connects to an existing Unix API socket, frames NDJSON lines, and
;; routes stderr to `*jcode-emacs-log*'.

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'jcode-emacs-protocol)

(defvar jcode-emacs-jcode-command "jcode"
  "Path or name of the jcode executable.
This variable is `defcustom'-ed in `jcode-emacs.el'.")

(defvar jcode-emacs--connection nil
  "Currently active jcode-emacs bridge connection, or nil.")

(defvar jcode-emacs-reconnect-max-attempts 5
  "Maximum consecutive reconnect attempts after a disconnect.")

(defvar jcode-emacs-reconnect-initial-delay 0.1
  "Initial reconnect delay in seconds.")

(defvar jcode-emacs-reconnect-max-delay 5.0
  "Maximum reconnect delay in seconds.")

(defvar jcode-emacs-reconnect-backoff-factor 2.0
  "Factor applied to the reconnect delay after each failed attempt.")

(declare-function jcode-emacs-protocol-fatal "jcode-emacs-protocol" (conn message))
(declare-function jcode-emacs-protocol-hello "jcode-emacs-protocol" (conn &optional callback timeout))
(declare-function jcode-emacs-protocol--notify-status "jcode-emacs-protocol" (conn))

(defun jcode-emacs-transport--decode-chunk (chunk)
  "Return CHUNK as a decoded UTF-8 string.
Process coding systems normally hand us a multibyte string, but raw
bytes are decoded defensively when a process is created without coding."
  (cond
   ((multibyte-string-p chunk) chunk)
   ((stringp chunk) (decode-coding-string chunk 'utf-8-unix))
   (t "")))

(defun jcode-emacs-transport-feed (conn chunk)
  "Feed CHUNK into CONN's NDJSON line framer.
CHUNK may contain partial lines, several lines at once, or a very large
line spanning many calls.  Complete lines are dispatched in order."
  (unless (jcode-emacs--connection-fatal conn)
    (let ((str (jcode-emacs-transport--decode-chunk chunk)))
      (setf (jcode-emacs--connection-read-buffer conn)
            (concat (or (jcode-emacs--connection-read-buffer conn) "") str))
      (let ((buf (jcode-emacs--connection-read-buffer conn))
            (continue t))
        (while (and continue (string-match "\n" buf))
          (let* ((pos (match-beginning 0))
                 (line (substring buf 0 pos))
                 (rest (substring buf (1+ pos))))
            (setq buf rest)
            (when (string-match "\r$" line)
              (setq line (substring line 0 (match-beginning 0))))
            (unless (string-empty-p line)
              (jcode-emacs-protocol-handle-line conn line))
            (when (jcode-emacs--connection-fatal conn)
              (setq continue nil))))
        (setf (jcode-emacs--connection-read-buffer conn) buf)))))

(defun jcode-emacs-transport--filter (conn proc chunk)
  "Process filter for CONN's PROC, feeding CHUNK to the framer."
  (when (eq proc (jcode-emacs--connection-process conn))
    (condition-case err
        (jcode-emacs-transport-feed conn chunk)
      (error
       (jcode-emacs-protocol-log "filter error: %S" err)))))

(defun jcode-emacs-transport--sentinel (conn proc event)
  "Process sentinel for CONN's PROC.
Records disconnects and nonzero exits without touching user buffers."
  (when (eq proc (jcode-emacs--connection-process conn))
    (unless (process-live-p proc)
      (let ((status (process-exit-status proc)))
        (jcode-emacs-protocol-log "bridge process exited (%s, status %s)"
                                  (string-trim (or event "")) status)
        (setf (jcode-emacs--connection-process conn) nil)
        (jcode-emacs-transport--cancel-pending conn)
        (unless (jcode-emacs--connection-fatal conn)
          (if (or (eq (jcode-emacs--connection-transport conn) 'socket)
                  (and (integerp status) (zerop status)))
              (setf (jcode-emacs--connection-status conn) 'disconnected
                    (jcode-emacs--connection-last-error conn)
                    (format "connection closed: %s"
                            (string-trim (or event ""))))
            (setf (jcode-emacs--connection-status conn) 'error
                  (jcode-emacs--connection-last-error conn)
                  (format "jcode api-bridge exited with status %s" status)))
          (jcode-emacs-protocol--notify-status conn)
          (jcode-emacs-transport--schedule-reconnect conn))))))

(defun jcode-emacs-transport--api-socket-path ()
  "Resolve the default harness API Unix socket path.
Order: JCODE_API_SOCKET, JCODE_RUNTIME_DIR, XDG_RUNTIME_DIR, TMPDIR,
then `temporary-file-directory'; the file name is `jcode-api.sock'."
  (let ((env (lambda (name)
               (let ((value (getenv name)))
                 (and (stringp value) (not (string-empty-p value)) value)))))
    (or (funcall env "JCODE_API_SOCKET")
        (let ((dir (or (funcall env "JCODE_RUNTIME_DIR")
                       (funcall env "XDG_RUNTIME_DIR")
                       (funcall env "TMPDIR"))))
          (and dir (expand-file-name "jcode-api.sock" dir)))
        (expand-file-name "jcode-api.sock" temporary-file-directory))))

(defun jcode-emacs-transport--resolve-executable (command)
  "Return an executable path for COMMAND, or nil."
  (cond
   ((not (stringp command)) nil)
   ((file-name-absolute-p command)
    (and (file-executable-p command) command))
   ((executable-find command))
   (t nil)))

(defun jcode-emacs-transport--cancel-reconnect (conn)
  "Cancel CONN's pending reconnect timer, if any."
  (when (jcode-emacs--connection-reconnect-timer conn)
    (cancel-timer (jcode-emacs--connection-reconnect-timer conn))
    (setf (jcode-emacs--connection-reconnect-timer conn) nil)))

(defun jcode-emacs-transport--reconnect-delay (attempt)
  "Return the backoff delay in seconds for reconnect ATTEMPT (0-based)."
  (let ((base (if (boundp 'jcode-emacs-reconnect-initial-delay)
                  jcode-emacs-reconnect-initial-delay
                0.1))
        (factor (if (boundp 'jcode-emacs-reconnect-backoff-factor)
                    jcode-emacs-reconnect-backoff-factor
                  2.0))
        (cap (if (boundp 'jcode-emacs-reconnect-max-delay)
                 jcode-emacs-reconnect-max-delay
               5.0)))
    (min cap (* base (expt factor (max 0 attempt))))))

(defun jcode-emacs-transport--schedule-reconnect (conn)
  "Schedule a bounded exponential-backoff reconnect for CONN."
  (when (and (not (jcode-emacs--connection-fatal conn))
             (not (jcode-emacs--connection-reconnect-disabled conn))
             (not (jcode-emacs--connection-reconnect-timer conn)))
    (let* ((attempts (or (jcode-emacs--connection-reconnect-attempts conn) 0))
           (max-attempts (if (boundp 'jcode-emacs-reconnect-max-attempts)
                             jcode-emacs-reconnect-max-attempts
                           5)))
      (if (>= attempts max-attempts)
          (progn
            (setf (jcode-emacs--connection-last-error conn)
                  (format "reconnect failed after %d attempts" attempts))
            (jcode-emacs-protocol--notify-status conn))
        (let ((delay (jcode-emacs-transport--reconnect-delay attempts)))
          (setf (jcode-emacs--connection-reconnect-timer conn)
                (run-with-timer delay nil
                                #'jcode-emacs-transport--reconnect-attempt conn))
          (jcode-emacs-protocol--notify-status conn))))))

(defun jcode-emacs-transport--reconnect-attempt (conn)
  "Perform one reconnect attempt for CONN, scheduling the next on failure."
  (setf (jcode-emacs--connection-reconnect-timer conn) nil)
  (unless (or (jcode-emacs--connection-fatal conn)
              (jcode-emacs--connection-reconnect-disabled conn))
    (let ((attempt (1+ (or (jcode-emacs--connection-reconnect-attempts conn) 0))))
      (setf (jcode-emacs--connection-reconnect-attempts conn) attempt)
      (condition-case err
          (let ((started (jcode-emacs-transport-start conn)))
            (if (or started (jcode-emacs--connection-process conn)
                    (jcode-emacs--connection-send-function conn))
                (progn
                  (jcode-emacs-protocol-hello
                   conn
                   (lambda (frame)
                     (when (and (hash-table-p frame)
                                (equal (gethash "ev" frame) "hello_ok"))
                       (setf (jcode-emacs--connection-reconnect-attempts conn) 0
                             (jcode-emacs--connection-reconnect-disabled conn) nil))))
                  (jcode-emacs-protocol--notify-status conn))
              (jcode-emacs-transport--schedule-reconnect conn)))
        (error
         (setf (jcode-emacs--connection-status conn) 'disconnected
               (jcode-emacs--connection-last-error conn)
               (format "reconnect attempt %d failed: %s"
                       attempt (error-message-string err)))
         (jcode-emacs-protocol--notify-status conn)
         (jcode-emacs-transport--schedule-reconnect conn))))))

(defun jcode-emacs-transport-start (conn &optional command)
  "Start the bridge for CONN according to its `transport' slot.
COMMAND overrides `jcode-emacs-jcode-command' for stdio transport.
Returns the process object."
  (let* ((kind (jcode-emacs--connection-transport conn))
         (log-buffer (get-buffer-create jcode-emacs-log-buffer-name))
         (proc nil))
    (setf (jcode-emacs--connection-status conn) 'connecting
          (jcode-emacs--connection-fatal conn) nil
          (jcode-emacs--connection-last-error conn) nil
          (jcode-emacs--connection-read-buffer conn) ""
          (jcode-emacs--connection-consecutive-malformed conn) 0)
    (pcase kind
      ('socket
       (let ((path (jcode-emacs-transport--api-socket-path)))
         (condition-case err
             (progn
               (unless (file-exists-p path)
                 (error "API socket not found: %s" path))
               (setq proc
                     (make-network-process
                      :name "jcode-emacs"
                      :family 'local
                      :service path
                      :coding 'utf-8-unix
                      :filter (lambda (p chunk) (jcode-emacs-transport--filter conn p chunk))
                      :sentinel (lambda (p event) (jcode-emacs-transport--sentinel conn p event))
                      :noquery t)))
           (error
            (let ((reason (error-message-string err)))
              (when (string-match-p "^make client process failed" reason)
                (setq reason (car (split-string reason ","))))
              (setf (jcode-emacs--connection-status conn) 'disconnected
                    (jcode-emacs--connection-process conn) nil
                    (jcode-emacs--connection-last-error conn)
                    (format "API socket connection failed: %s" reason)))
            (jcode-emacs-protocol--notify-status conn)
            (setq proc nil)))))
      (_
       (let* ((wanted (or command jcode-emacs-jcode-command))
              (resolved (jcode-emacs-transport--resolve-executable wanted)))
         (unless resolved
           (error "jcode-emacs: jcode executable not found: %s" wanted))
         (setq proc
               (make-process
                :name "jcode-emacs api-bridge"
                :command (list resolved "api-bridge" "--stdio")
                :buffer nil
                :stderr log-buffer
                :coding 'utf-8-unix
                :connection-type 'pipe
                :noquery t
                :filter (lambda (p chunk) (jcode-emacs-transport--filter conn p chunk))
                :sentinel (lambda (p event) (jcode-emacs-transport--sentinel conn p event)))))))
    (when proc
      (setf (jcode-emacs--connection-process conn) proc))
    proc))

(defun jcode-emacs-transport-send (conn payload)
  "Send PAYLOAD string to CONN.
Uses CONN's `send-function' when set (tests/custom transports), otherwise
writes to the live process."
  (cond
   ((jcode-emacs--connection-send-function conn)
    (funcall (jcode-emacs--connection-send-function conn) payload))
   ((and (jcode-emacs--connection-process conn)
         (process-live-p (jcode-emacs--connection-process conn)))
    (process-send-string (jcode-emacs--connection-process conn) payload))
   (t
    (error "jcode-emacs: connection is not live"))))

(defun jcode-emacs-transport--cancel-pending (conn)
  "Cancel and clear all pending request timers on CONN."
  (let ((pending (jcode-emacs--connection-pending conn)))
    (maphash (lambda (_id entry)
               (let ((timer (plist-get entry :timer)))
                 (when timer
                   (cancel-timer timer))))
             pending)
    (clrhash pending)))

(defun jcode-emacs-transport--teardown (conn)
  "Cancel pending work and delete CONN's process without changing status."
  (jcode-emacs-transport--cancel-pending conn)
  (jcode-emacs-transport--cancel-reconnect conn)
  (let ((proc (jcode-emacs--connection-process conn)))
    (setf (jcode-emacs--connection-process conn) nil)
    (when (processp proc)
      (when (process-live-p proc)
        (ignore-errors (process-send-eof proc))
        (ignore-errors (delete-process proc))))))

(defun jcode-emacs-transport-stop (conn)
  "Stop CONN's process and mark it disconnected (unless it already errored)."
  (setf (jcode-emacs--connection-reconnect-disabled conn) t)
  (jcode-emacs-transport--cancel-reconnect conn)
  (jcode-emacs-transport--teardown conn)
  (unless (eq (jcode-emacs--connection-status conn) 'error)
    (setf (jcode-emacs--connection-status conn) 'disconnected))
  (jcode-emacs-protocol--notify-status conn))

(defun jcode-emacs-reconnect ()
  "Reconnect the current bridge connection and perform `hello' again."
  (interactive)
  (let ((conn jcode-emacs--connection))
    (unless conn
      (user-error "jcode-emacs: not connected; run M-x jcode-emacs first"))
    (jcode-emacs-transport-stop conn)
    (setf (jcode-emacs--connection-fatal conn) nil
          (jcode-emacs--connection-last-error conn) nil
          (jcode-emacs--connection-reconnect-attempts conn) 0
          (jcode-emacs--connection-reconnect-disabled conn) nil)
    (when (jcode-emacs-transport-start conn)
      (jcode-emacs-protocol-hello conn))
    conn))

(provide 'jcode-emacs-transport)

;;; jcode-emacs-transport.el ends here
