;;; jcode-emacs-protocol.el --- harness API v1 codec and dispatch -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; Harness API v1 protocol layer: NDJSON frame parsing, version
;; validation, `reply_to' request correlation with timeouts, `hello'
;; handshake, capability discovery, and event dispatch skeleton.
;;
;; This module never touches UI buffers directly.  It only parses frames
;; and updates connection state, keeping the single-threaded filter path
;; non-blocking (see docs/architecture/emacs-ui/adr/ADR-0003-event-loop.md).

;;; Code:

(require 'cl-lib)
(require 'json)
(require 'subr-x)

(defconst jcode-emacs-protocol--version 1
  "Harness API major version supported by this client.")

(defconst jcode-emacs-protocol--client-name "jcode-emacs/0.1.0"
  "Client identity sent in the `hello' request.")

(defconst jcode-emacs-log-buffer-name "*jcode-emacs-log*"
  "Buffer name used for bridge stderr and protocol diagnostics.")

(cl-defstruct (jcode-emacs--connection (:constructor jcode-emacs--connection-create))
  "State for one bridge connection (one session in later milestones)."
  process
  (transport 'stdio)
  send-function
  (next-id 1)
  (pending (make-hash-table :test 'equal))
  capabilities
  server-version
  (protocol-version jcode-emacs-protocol--version)
  status
  last-error
  fatal
  (unknown-events 0)
  (malformed-count 0)
  (consecutive-malformed 0)
  (read-buffer "")
  event-handler
  status-callback
  owner-buffer
  working-dir
  dialogue-entry
  (ready-callbacks nil)
  session
  (reconnect-attempts 0)
  reconnect-timer
  reconnect-disabled)

(defun jcode-emacs-protocol-log (format-string &rest args)
  "Append a timestamped diagnostic line to `*jcode-emacs-log*'."
  (let ((line (apply #'format format-string args)))
    (with-current-buffer (get-buffer-create jcode-emacs-log-buffer-name)
      (let ((inhibit-read-only t))
        (goto-char (point-max))
        (unless (bolp)
          (insert "\n"))
        (insert (format-time-string "[%Y-%m-%dT%H:%M:%S] ")
                line "\n")))
    line))

(defun jcode-emacs-protocol--notify-status (conn)
  "Invoke CONN's status callback, if any, swallowing callback errors."
  (let ((callback (jcode-emacs--connection-status-callback conn)))
    (when callback
      (condition-case err
          (funcall callback conn)
        (error
         (jcode-emacs-protocol-log "status callback error: %S" err))))))

(defun jcode-emacs-protocol-hello-frame (&optional id)
  "Build the `hello' request frame as an alist, using request ID.
The frame opts into `tool_output_delta' because the bridge only chunks
large tool outputs when the client advertises that it can render them."
  (let ((id (or id 1)))
    (list (cons "v" jcode-emacs-protocol--version)
          (cons "id" id)
          (cons "req" "hello")
          (cons "min_version" 1)
          (cons "max_version" 1)
          (cons "client" jcode-emacs-protocol--client-name)
          (cons "supports_tool_output_delta" t))))

(defun jcode-emacs-protocol-encode-frame (frame)
  "Encode FRAME (alist or hash-table) as a single-line JSON string."
  (json-encode frame))

(defun jcode-emacs-protocol-parse-line (line)
  "Parse one JSON LINE into a hash-table frame.
Returns nil if LINE is not a JSON object."
  (with-temp-buffer
    (insert line)
    (goto-char (point-min))
    (let ((value (json-parse-buffer :object-type 'hash-table
                                    :array-type 'list
                                    :null-object nil
                                    :false-object :false)))
      (and (hash-table-p value) value))))

(defun jcode-emacs-protocol-capability-p (conn capability)
  "Return non-nil when CONN advertised CAPABILITY in `hello_ok'."
  (and (member capability (jcode-emacs--connection-capabilities conn)) t))

(defun jcode-emacs-protocol--normalize-capabilities (capabilities)
  (cond
   ((listp capabilities) (copy-sequence capabilities))
   ((vectorp capabilities) (append capabilities nil))
   (t nil)))

(defun jcode-emacs-protocol--handle-hello-ok (conn frame)
  "Apply `hello_ok' FRAME state to CONN.
Returns non-nil when the negotiated version is supported."
  (let ((version (gethash "version" frame))
        (server (gethash "server" frame))
        (capabilities (gethash "capabilities" frame)))
    (if (not (equal version jcode-emacs-protocol--version))
        (progn
          (jcode-emacs-protocol-fatal
           conn
           (format "server negotiated harness API v%S but this client requires v%d"
                   version jcode-emacs-protocol--version))
          nil)
      (setf (jcode-emacs--connection-protocol-version conn) version
            (jcode-emacs--connection-server-version conn) server
            (jcode-emacs--connection-capabilities conn)
            (jcode-emacs-protocol--normalize-capabilities capabilities)
            (jcode-emacs--connection-reconnect-attempts conn) 0
            (jcode-emacs--connection-reconnect-disabled conn) nil
            (jcode-emacs--connection-status conn) 'ready)
      (jcode-emacs-protocol--notify-status conn)
      (let ((callbacks (nreverse (jcode-emacs--connection-ready-callbacks conn))))
        (setf (jcode-emacs--connection-ready-callbacks conn) nil)
        (dolist (cb callbacks)
          (condition-case err
              (funcall cb conn)
            (error
             (jcode-emacs-protocol-log "ready callback error: %S" err)))))
      t)))

(defun jcode-emacs-protocol-fatal (conn message)
  "Mark CONN failed with MESSAGE and tear down its transport."
  (setf (jcode-emacs--connection-fatal conn) t
        (jcode-emacs--connection-status conn) 'error
        (jcode-emacs--connection-last-error conn) message)
  (jcode-emacs-protocol-log "fatal: %s" message)
  (if (fboundp 'jcode-emacs-transport-stop)
      (jcode-emacs-transport-stop conn)
    (jcode-emacs-protocol--notify-status conn)))

(defconst jcode-emacs-protocol-known-events
  '("hello_ok" "ok" "error" "runtime_command_result" "connection_phase"
    "sessions" "attached" "session_forked" "history" "session_recovery"
    "session_status" "session_renamed" "compacted"
    "text_delta" "text_done" "text_replace"
    "reasoning_delta" "reasoning_done"
    "tool_start" "tool_input_delta" "tool_exec" "tool_output_delta"
    "tool_done" "tool_call" "tools" "side_pane_images"
    "background_progress" "background_tool_result" "mcp_ready"
    "token_usage" "context_cap_changed" "kv_cache_miss"
    "model_info" "models" "runtime_info"
    "todo_state" "side_panel_state" "applet_state"
    "files" "file_content" "text_matches" "file_status"
    "credential_updated" "turn_stopped" "turn_done"
    "message_accepted" "peer_user_message" "soft_interrupt_injected"
    "soft_interrupts_cancelled" "permission_request" "wake_requested"
    "pong")
  "Server event kinds documented for harness API v1.
Unknown kinds (including the literal \"unknown\") are skipped and counted.")

(defun jcode-emacs-protocol--handle-reply (conn frame reply-to ev)
  "Resolve request REPLY_TO on CONN with FRAME.
EV is the event tag from FRAME."
  (let ((entry (gethash reply-to (jcode-emacs--connection-pending conn))))
    (if (not entry)
        (jcode-emacs-protocol-log "ignoring reply for unknown request id %S" reply-to)
      (when (plist-get entry :timer)
        (cancel-timer (plist-get entry :timer)))
      (remhash reply-to (jcode-emacs--connection-pending conn)))
    (when (equal ev "hello_ok")
      (jcode-emacs-protocol--handle-hello-ok conn frame))
    (when (and entry (plist-get entry :callback))
      (condition-case err
          (funcall (plist-get entry :callback) frame)
        (error
         (jcode-emacs-protocol-log "reply callback error: %S" err))))
    'reply))

(defun jcode-emacs-protocol-dispatch (conn frame)
  "Validate and dispatch one parsed server FRAME on CONN.
Returns one of `version-mismatch', `reply', `unknown' or `dispatched'."
  (let ((v (gethash "v" frame))
        (ev (gethash "ev" frame))
        (reply-to (gethash "reply_to" frame)))
    (cond
     ((not (equal v jcode-emacs-protocol--version))
      (jcode-emacs-protocol-fatal
       conn
       (format "unsupported harness API version %S (this client requires v%d); upgrade jcode-emacs or jcode"
               v jcode-emacs-protocol--version))
      'version-mismatch)
     (reply-to
      (jcode-emacs-protocol--handle-reply conn frame reply-to ev))
     ((or (not (stringp ev))
          (equal ev "unknown")
          (not (member ev jcode-emacs-protocol-known-events)))
      (setf (jcode-emacs--connection-unknown-events conn)
            (1+ (jcode-emacs--connection-unknown-events conn)))
      (jcode-emacs-protocol-log "skipping unknown event %S" ev)
      'unknown)
     (t
      (when (equal ev "hello_ok")
        (jcode-emacs-protocol--handle-hello-ok conn frame))
      (let ((handler (jcode-emacs--connection-event-handler conn)))
        (when handler
          (condition-case err
              (funcall handler conn ev frame)
            (error
             (jcode-emacs-protocol-log "event handler error for %s: %S" ev err)))))
      'dispatched))))

(defun jcode-emacs-protocol--malformed (conn line reason)
  "Record a malformed frame for CONN and fail after too many in a row."
  (setf (jcode-emacs--connection-malformed-count conn)
        (1+ (jcode-emacs--connection-malformed-count conn))
        (jcode-emacs--connection-consecutive-malformed conn)
        (1+ (jcode-emacs--connection-consecutive-malformed conn)))
  (jcode-emacs-protocol-log
   "malformed frame (%s): %s" reason
   (if (> (length line) 200)
       (concat (substring line 0 200) "...")
     line))
  (when (>= (jcode-emacs--connection-consecutive-malformed conn) 20)
    (jcode-emacs-protocol-fatal conn "too many consecutive malformed frames")))

(defun jcode-emacs-protocol-handle-line (conn line)
  "Parse and dispatch a complete NDJSON LINE for CONN."
  (condition-case err
      (let ((frame (jcode-emacs-protocol-parse-line line)))
        (if (not frame)
            (progn
              (jcode-emacs-protocol--malformed conn line "frame is not a JSON object")
              nil)
          (setf (jcode-emacs--connection-consecutive-malformed conn) 0)
          (jcode-emacs-protocol-dispatch conn frame)))
    (error
     (jcode-emacs-protocol--malformed conn line (error-message-string err))
     nil)))

(defun jcode-emacs-protocol-request (conn req &optional params callback timeout)
  "Send request REQ on CONN and correlate its reply.
PARAMS is an alist of extra request fields.  CALLBACK is called with the
reply frame.  TIMEOUT, when non-nil, is a number of seconds after which
CALLBACK receives a synthetic `error' frame with code `timeout'.
Returns the request id."
  (let* ((id (jcode-emacs--connection-next-id conn))
         (frame (append (list (cons "v" jcode-emacs-protocol--version)
                              (cons "id" id)
                              (cons "req" req))
                        params))
         (json (jcode-emacs-protocol-encode-frame frame)))
    (setf (jcode-emacs--connection-next-id conn) (1+ id))
    (let ((timer (and timeout
                      (run-with-timer timeout nil
                                      #'jcode-emacs-protocol--timeout conn id))))
      (puthash id (list :callback callback :timer timer :req req)
               (jcode-emacs--connection-pending conn)))
    (jcode-emacs-transport-send conn (concat json "\n"))
    id))

(defun jcode-emacs-protocol--timeout (conn id)
  "Expire pending request ID on CONN and notify its callback."
  (let ((entry (gethash id (jcode-emacs--connection-pending conn))))
    (when entry
      (remhash id (jcode-emacs--connection-pending conn))
      (let ((frame (make-hash-table :test 'equal)))
        (puthash "v" jcode-emacs-protocol--version frame)
        (puthash "reply_to" id frame)
        (puthash "ev" "error" frame)
        (puthash "code" "timeout" frame)
        (puthash "message" (format "request %s timed out" (plist-get entry :req)) frame)
        (jcode-emacs-protocol-log "request %s timed out" (plist-get entry :req))
        (let ((callback (plist-get entry :callback)))
          (when callback
            (condition-case err
                (funcall callback frame)
              (error
               (jcode-emacs-protocol-log "timeout callback error: %S" err)))))))))

(defun jcode-emacs-protocol-when-ready (conn function)
  "Call FUNCTION with CONN once its `hello' handshake is ready.
When CONN is already ready, calls FUNCTION synchronously.  For dead
connections (`disconnected'/`error') nothing is queued; returns nil."
  (let ((status (jcode-emacs--connection-status conn)))
    (cond
     ((eq status 'ready)
      (funcall function conn)
      conn)
     ((eq status 'connecting)
      (push function (jcode-emacs--connection-ready-callbacks conn))
      conn)
     (t nil))))

(defun jcode-emacs-protocol-hello (conn &optional callback timeout)
  "Send the `hello' handshake on CONN.
CALLBACK receives the `hello_ok' (or `error') reply frame.  TIMEOUT
defaults to 10 seconds."
  (jcode-emacs-protocol-request
   conn "hello"
   (list (cons "min_version" 1)
         (cons "max_version" 1)
         (cons "client" jcode-emacs-protocol--client-name)
         (cons "supports_tool_output_delta" t))
   callback
   (or timeout 10)))

(provide 'jcode-emacs-protocol)

;;; jcode-emacs-protocol.el ends here
