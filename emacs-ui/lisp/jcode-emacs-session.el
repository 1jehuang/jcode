;;; jcode-emacs-session.el --- session state, registry and turn FSM -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; Session state layer for emacs-ui: the session struct, session
;; registry, turn state machine, and the 50ms coalescing event queue.
;; Process filters only enqueue events here; a timer drains the queue in
;; bounded batches so input stays responsive (ADR-0003).

;;; Code:

(require 'cl-lib)
(require 'subr-x)
(require 'jcode-emacs-protocol)

(defvar jcode-emacs-stream-flush-interval 0.05
  "Seconds between coalesced event flushes.
This variable is `defcustom'-ed in `jcode-emacs.el'.")

(defvar jcode-emacs-session-flush-batch-limit 500
  "Maximum number of queued events processed per flush batch.")

(defvar jcode-emacs--session-counter 0
  "Counter used to generate session ids when none is supplied.")

(defvar jcode-emacs--sessions (make-hash-table :test 'equal)
  "Registry mapping session id strings to `jcode-emacs--session' structs.")

(cl-defstruct (jcode-emacs--session (:constructor jcode-emacs--session-create))
  "State for one jcode conversation session."
  id
  buffer
  input-buffer
  connection
  status
  connection-phase
  turn
  (blocks (make-hash-table :test 'equal))
  stream-key
  last-assistant-key
  reasoning-key
  (messages nil)
  (pending-user-bubbles nil)
  (queue-head nil)
  (queue-tail nil)
  flush-timer
  (tools (make-hash-table :test 'equal))
  tool-last-call-id
  tool-spinner-timer
  (background-tasks (make-hash-table :test 'equal))
  (soft-interrupts nil)
  (pending-soft-interrupts 0)
  (input-ring nil)
  model
  provider
  reasoning-effort
  usage
  context-cap
  last-turn-usage
  title
  display-title
  working-dir
  saved
  archived
  auth-method
  account-label
  todos
  side-panel
  models
  models-current
  runtime-info
  (pending-images nil)
  (created-by-client nil)
  side-window-source
  (side-window-hidden nil)
  memory-result
  last-error)

(declare-function jcode-emacs-chat-mode--open-buffer "jcode-emacs-chat-mode" (session))
(declare-function jcode-emacs-input-open "jcode-emacs-input" (session))
(declare-function jcode-emacs-render-text-delta "jcode-emacs-render"
                  (session text &optional message-id))
(declare-function jcode-emacs-render-text-done "jcode-emacs-render"
                  (session &optional message-id))
(declare-function jcode-emacs-render-text-replace "jcode-emacs-render"
                  (session text &optional message-id))
(declare-function jcode-emacs-render-reasoning-delta "jcode-emacs-render" (session text))
(declare-function jcode-emacs-render-reasoning-done "jcode-emacs-render"
                  (session &optional duration-secs))
(declare-function jcode-emacs-render-history "jcode-emacs-render" (session messages))
(declare-function jcode-emacs-render-user-message "jcode-emacs-render"
                  (session content &optional queued))
(declare-function jcode-emacs-render-peer-user-message "jcode-emacs-render"
                  (session content))
(declare-function jcode-emacs-render-message-accepted "jcode-emacs-render" (session))
(declare-function jcode-emacs-render-insert-status "jcode-emacs-render"
                  (session text &optional kind))
(declare-function jcode-emacs-render-discard-turn-assistant "jcode-emacs-render" (session))
(declare-function jcode-emacs-render-refresh-header "jcode-emacs-render" (session))
(declare-function jcode-emacs-render-soft-interrupt-preview "jcode-emacs-render"
                  (session content))
(declare-function jcode-emacs-input-refresh-mode-line "jcode-emacs-input" (session))
(declare-function jcode-emacs-tools-handle-start "jcode-emacs-tools" (session frame))
(declare-function jcode-emacs-tools-handle-input-delta "jcode-emacs-tools" (session frame))
(declare-function jcode-emacs-tools-handle-exec "jcode-emacs-tools" (session frame))
(declare-function jcode-emacs-tools-handle-output-delta "jcode-emacs-tools" (session frame))
(declare-function jcode-emacs-tools-handle-done "jcode-emacs-tools" (session frame))
(declare-function jcode-emacs-tools-handle-background-progress "jcode-emacs-tools"
                  (session frame))
(declare-function jcode-emacs-tools-handle-soft-interrupt-injected "jcode-emacs-tools"
                  (session frame))
(declare-function jcode-emacs-tools-handle-soft-interrupts-cancelled "jcode-emacs-tools"
                  (session frame))
(declare-function jcode-emacs-tools-background-summary "jcode-emacs-tools" (session))
(declare-function jcode-emacs-tools-stop-spinner "jcode-emacs-tools" (session))
(declare-function jcode-emacs-render-clear-transcript "jcode-emacs-render"
                  (session &optional keep-turn))
(declare-function jcode-emacs-sessions-handle-sessions "jcode-emacs-sessions" (frame))
(declare-function jcode-emacs-sessions-handle-attached "jcode-emacs-sessions"
                  (frame &optional conn))
(declare-function jcode-emacs-sessions-handle-renamed "jcode-emacs-sessions" (frame))
(declare-function jcode-emacs-panels-handle-todo-state "jcode-emacs-panels"
                  (session frame))
(declare-function jcode-emacs-panels-handle-side-panel-state "jcode-emacs-panels"
                  (session frame))
(declare-function jcode-emacs-panels-handle-token-usage "jcode-emacs-panels"
                  (session frame))
(declare-function jcode-emacs-panels-handle-model-info "jcode-emacs-panels"
                  (session frame))
(declare-function jcode-emacs-panels-handle-context-cap-changed "jcode-emacs-panels"
                  (session frame))
(declare-function jcode-emacs-panels-handle-models "jcode-emacs-panels"
                  (session frame))
(declare-function jcode-emacs-panels-handle-runtime-info "jcode-emacs-panels"
                  (session frame))
(declare-function jcode-emacs-panels-header-line "jcode-emacs-panels" (session))
(declare-function jcode-emacs-commands-handle-compacted "jcode-emacs-commands"
                  (session frame))

;;; Registry and construction

(defun jcode-emacs-session-get (id)
  "Return the live session for ID, or nil."
  (and (stringp id) (gethash id jcode-emacs--sessions)))

(defun jcode-emacs-session-list ()
  "Return all registered sessions."
  (let (result)
    (maphash (lambda (_id session) (push session result)) jcode-emacs--sessions)
    (nreverse result)))

(defun jcode-emacs-session-register (session)
  "Register SESSION in the global session registry and return it."
  (when (jcode-emacs--session-id session)
    (puthash (jcode-emacs--session-id session) session
             jcode-emacs--sessions))
  session)

(defun jcode-emacs-session--cancel-timers (session)
  "Cancel all timers owned by SESSION (flush, spinner, reconnect)."
  (when (jcode-emacs--session-flush-timer session)
    (cancel-timer (jcode-emacs--session-flush-timer session))
    (setf (jcode-emacs--session-flush-timer session) nil))
  (when (fboundp 'jcode-emacs-tools-stop-spinner)
    (jcode-emacs-tools-stop-spinner session))
  (let ((conn (jcode-emacs--session-connection session)))
    (when (and conn (fboundp 'jcode-emacs-transport--cancel-reconnect))
      (ignore-errors (jcode-emacs-transport--cancel-reconnect conn)))))

(defun jcode-emacs-session-unregister (session)
  "Remove SESSION from the registry and cancel its timers."
  (jcode-emacs-session--cancel-timers session)
  (when (jcode-emacs--session-id session)
    (remhash (jcode-emacs--session-id session) jcode-emacs--sessions)))

(defun jcode-emacs-session--detach-and-close (session)
  "Detach SESSION from its bridge, stop the process, cancel timers.
Removes SESSION from the registry; archives only when
`jcode-emacs-archive-on-kill' is non-nil and this client created it."
  (let ((conn (jcode-emacs--session-connection session))
        (id (jcode-emacs--session-id session))
        (archive-on-kill (and (boundp 'jcode-emacs-archive-on-kill)
                              (symbol-value 'jcode-emacs-archive-on-kill))))
    (when (and conn (jcode-emacs-session--connection-live-p conn)
               (stringp id))
      (when (and archive-on-kill
                 (jcode-emacs--session-created-by-client session))
        (ignore-errors
          (jcode-emacs-protocol-request
           conn "archive_session"
           (list (cons "session_id" id))
           nil 1)))
      (ignore-errors
        (jcode-emacs-protocol-request
         conn "detach_session"
         (list (cons "session_id" id))
         nil 1)))
    (when conn
      (when (fboundp 'jcode-emacs-transport-stop)
        (ignore-errors (jcode-emacs-transport-stop conn)))
      (when (and (boundp 'jcode-emacs--connection)
                 (eq (symbol-value 'jcode-emacs--connection) conn))
        (set 'jcode-emacs--connection nil))
      (let ((owner (jcode-emacs--connection-owner-buffer conn)))
        (when (and owner (buffer-live-p owner)
                   (boundp 'jcode-emacs--buffer-connection)
                   (eq (buffer-local-value 'jcode-emacs--buffer-connection owner)
                       conn))
          (with-current-buffer owner
            (set (make-local-variable 'jcode-emacs--buffer-connection) nil))))
      (setf (jcode-emacs--session-connection session) nil
            (jcode-emacs--connection-session conn) nil))
    (jcode-emacs-session--cancel-timers session)
    (setf (jcode-emacs--session-queue-head session) nil
          (jcode-emacs--session-queue-tail session) nil)
    (jcode-emacs-session-unregister session)))

(defun jcode-emacs-session--close (session)
  "Close SESSION locally: detach, stop its connection, kill its buffers.
The session is removed from the registry and cannot be reused; the
daemon session itself is not deleted unless `jcode-emacs-archive-on-kill'
requests archiving as in `jcode-emacs-session--detach-and-close'."
  (when (jcode-emacs--session-p session)
    (let ((chat (jcode-emacs--session-buffer session))
          (input (jcode-emacs--session-input-buffer session)))
      (setf (jcode-emacs--session-buffer session) nil
            (jcode-emacs--session-input-buffer session) nil)
      (jcode-emacs-session--detach-and-close session)
      (when (buffer-live-p chat)
        (with-current-buffer chat
          (when (local-variable-p 'jcode-emacs--session)
            (set (make-local-variable 'jcode-emacs--session) nil)))
        (kill-buffer chat))
      (when (buffer-live-p input)
        (with-current-buffer input
          (when (local-variable-p 'jcode-emacs-input--session)
            (set (make-local-variable 'jcode-emacs-input--session) nil)))
        (kill-buffer input)))))

(defun jcode-emacs-session--close-others (&optional keep)
  "Close every registered session except KEEP (single-session model)."
  (dolist (session (jcode-emacs-session-list))
    (unless (eq session keep)
      (jcode-emacs-session--close session))))

(defun jcode-emacs-session-current ()
  "Return the session bound to the current buffer.
Falls back to the sole registered session when the buffer is not bound."
  (let ((chat (and (boundp 'jcode-emacs--session)
                   (symbol-value 'jcode-emacs--session)))
        (input (and (boundp 'jcode-emacs-input--session)
                    (symbol-value 'jcode-emacs-input--session)))
        (info (and (boundp 'jcode-emacs-info--session)
                   (symbol-value 'jcode-emacs-info--session))))
    (or chat input info
        (let ((all (jcode-emacs-session-list)))
          (and (= (length all) 1) (car all))))))

(defun jcode-emacs-session-create (&optional id)
  "Create (or return existing) session for ID.
The session owns a read-only transcript buffer in `jcode-chat-mode' and
an independent input buffer in `jcode-emacs-input-mode'."
  (let* ((id (or id (format "session-%d"
                            (setq jcode-emacs--session-counter
                                  (1+ jcode-emacs--session-counter)))))
         (existing (jcode-emacs-session-get id)))
    (or existing
        (progn
          ;; Single-session model: a new session replaces every existing
          ;; one, including its connection/process and buffers.
          (jcode-emacs-session--close-others nil)
          (let ((session (jcode-emacs--session-create
                          :id id
                          :status "idle"
                          :turn (list :active nil :stopped nil :keys nil))))
            (jcode-emacs-session-register session)
            (jcode-emacs-chat-mode--open-buffer session)
            (jcode-emacs-input-open session)
            session)))))

;;; Event queue and coalescing

(defconst jcode-emacs-session--pre-bind-events
  '("todo_state" "side_panel_state" "applet_state" "session_status"
    "connection_phase" "session_renamed" "model_info" "token_usage"
    "context_cap_changed" "models" "runtime_info" "compacted"
    "session_recovery")
  "Session-scoped events that may arrive before `attached'.")

(defun jcode-emacs-session-route-event (ev frame)
  "Enqueue FRAME for the session named by its `session_id' field.
Returns the target session, or nil when the frame does not name a
registered session."
  (when (and (hash-table-p frame) (stringp ev))
    (cond
     ((equal ev "sessions")
      (when (fboundp 'jcode-emacs-sessions-handle-sessions)
        (jcode-emacs-sessions-handle-sessions frame))
      nil)
     ((member ev '("attached" "session_forked"))
      (when (fboundp 'jcode-emacs-sessions-handle-attached)
        (jcode-emacs-sessions-handle-attached frame)))
     (t
      (let* ((sid (gethash "session_id" frame))
             (session (jcode-emacs-session-get sid)))
        (when (and (null session)
                   (stringp sid) (not (string-empty-p sid))
                   (member ev jcode-emacs-session--pre-bind-events))
          (setq session (jcode-emacs-session-create sid)))
        (when session
          (jcode-emacs-session-enqueue-event session ev frame)
          session))))))

(defun jcode-emacs-session-enqueue-event (session ev frame)
  "Append (EV . FRAME) to SESSION's pending queue and arm the flush timer.
This function never touches buffers, so it is safe to call from a
process filter."
  (let ((item (list ev frame)))
    (if (jcode-emacs--session-queue-tail session)
        (progn
          (setcdr (jcode-emacs--session-queue-tail session) (list item))
          (setf (jcode-emacs--session-queue-tail session)
                (cdr (jcode-emacs--session-queue-tail session))))
      (setf (jcode-emacs--session-queue-head session) (list item)
            (jcode-emacs--session-queue-tail session)
            (jcode-emacs--session-queue-head session))))
  (jcode-emacs-session--schedule-flush session))

(defun jcode-emacs-session--pop-queue (session)
  "Pop and return the oldest queued event on SESSION, or nil."
  (let ((head (jcode-emacs--session-queue-head session)))
    (when head
      (setf (jcode-emacs--session-queue-head session) (cdr head))
      (when (null (jcode-emacs--session-queue-head session))
        (setf (jcode-emacs--session-queue-tail session) nil))
      (car head))))

(defun jcode-emacs-session--schedule-flush (session)
  "Arm SESSION's coalescing timer when it is not already armed."
  (unless (jcode-emacs--session-flush-timer session)
    (setf (jcode-emacs--session-flush-timer session)
          (run-with-timer (if (boundp 'jcode-emacs-stream-flush-interval)
                              jcode-emacs-stream-flush-interval
                            0.05)
                          nil #'jcode-emacs-session--timer-flush session))))

(defun jcode-emacs-session--timer-flush (session)
  "Timer callback: drain one bounded batch and reschedule if needed.
If SESSION's transcript buffer is gone, drop the queue and cancel timers."
  (setf (jcode-emacs--session-flush-timer session) nil)
  (let ((buf (jcode-emacs--session-buffer session)))
    (unless (and buf (buffer-live-p buf))
      (setf (jcode-emacs--session-queue-head session) nil
            (jcode-emacs--session-queue-tail session) nil)
      (jcode-emacs-session--cancel-timers session))
    (when (and (buffer-live-p buf) (jcode-emacs--session-queue-head session))
      (jcode-emacs-session--flush-batch session jcode-emacs-session-flush-batch-limit)
      (when (jcode-emacs--session-queue-head session)
        (jcode-emacs-session--schedule-flush session)))))

(defun jcode-emacs-session--flush-batch (session limit)
  "Process up to LIMIT queued events for SESSION.
Consecutive `text_delta' frames with the same `message_id' are merged
into a single append.  Returns the number of raw frames consumed."
  (let ((count 0))
    (while (and (< count limit)
                (jcode-emacs--session-queue-head session))
      (let* ((item (jcode-emacs-session--pop-queue session))
             (ev (car item))
             (frame (cadr item)))
        (setq count (1+ count))
        (if (equal ev "text_delta")
            (let* ((msgid (gethash "message_id" frame))
                   (text (or (gethash "text" frame) ""))
                   (next-head (jcode-emacs--session-queue-head session)))
              (while (and (< count limit) next-head
                          (equal (car (car next-head)) "text_delta")
                          (equal (gethash "message_id" (cadr (car next-head))) msgid))
                (let ((next (jcode-emacs-session--pop-queue session)))
                  (setq text (concat text (or (gethash "text" (cadr next)) "")))
                  (setq count (1+ count))
                  (setq next-head (jcode-emacs--session-queue-head session))))
              (jcode-emacs-render-text-delta session text msgid))
          (jcode-emacs-session--handle-event session ev frame))))
    count))

(defun jcode-emacs-session-flush (session)
  "Synchronously drain all queued events for SESSION.
Cancels the pending flush timer.  Useful for tests and batch replay."
  (when (jcode-emacs--session-flush-timer session)
    (cancel-timer (jcode-emacs--session-flush-timer session))
    (setf (jcode-emacs--session-flush-timer session) nil))
  (while (jcode-emacs--session-queue-head session)
    (jcode-emacs-session--flush-batch session jcode-emacs-session-flush-batch-limit))
  (jcode-emacs-render-refresh-header session))

;;; Turn state machine helpers

(defun jcode-emacs-session-turn-active-p (session)
  "Return non-nil when SESSION has an active turn."
  (plist-get (jcode-emacs--session-turn session) :active))

(defun jcode-emacs-session--refresh-ui (session)
  "Refresh header line and input mode-line for SESSION."
  (jcode-emacs-render-refresh-header session)
  (when (fboundp 'jcode-emacs-input-refresh-mode-line)
    (jcode-emacs-input-refresh-mode-line session)))

(defun jcode-emacs-session--ensure-turn (session)
  "Ensure SESSION has an active turn, starting one if needed."
  (unless (jcode-emacs-session-turn-active-p session)
    (setf (jcode-emacs--session-turn session)
          (list :active t :stopped nil :reason nil :message nil :keys nil
                :stop-line-inserted nil :started-at (float-time)))
    (jcode-emacs-session--refresh-ui session)))

(defun jcode-emacs-session-turn-add-key (session key)
  "Record block KEY as belonging to SESSION's current turn."
  (jcode-emacs-session--ensure-turn session)
  (let* ((turn (jcode-emacs--session-turn session))
         (keys (plist-get turn :keys)))
    (unless (member key keys)
      (setf (jcode-emacs--session-turn session)
            (plist-put (copy-sequence turn) :keys (cons key keys))))))

(defun jcode-emacs-session--handle-turn-stopped (session frame)
  "Handle `turn_stopped' for SESSION."
  (let ((reason (gethash "reason" frame))
        (message (gethash "message" frame))
        (turn (jcode-emacs--session-turn session)))
    (setf (jcode-emacs--session-turn session)
          (plist-put (plist-put (copy-sequence (or turn (list)))
                                :stopped t)
                     :reason reason))
    (setf (jcode-emacs--session-turn session)
          (plist-put (jcode-emacs--session-turn session) :message message))
    (jcode-emacs-render-discard-turn-assistant session)
    (jcode-emacs-render-insert-status
     session
     (format "turn stopped: %s" (or message (format "%s" reason)))
     'error)
    (setf (jcode-emacs--session-turn session)
          (plist-put (jcode-emacs--session-turn session) :stop-line-inserted t))
    (jcode-emacs-session--refresh-ui session)))

(defun jcode-emacs-session--handle-turn-done (session frame)
  "Handle `turn_done' for SESSION, discarding failed-turn assistant text."
  (let* ((success (gethash "success" frame))
         (turn (jcode-emacs--session-turn session))
         (stopped (plist-get turn :stopped))
         (failed (or (eq success :false) stopped)))
    (when failed
      (jcode-emacs-render-discard-turn-assistant session)
      (unless (plist-get turn :stop-line-inserted)
        (jcode-emacs-render-insert-status
         session
         (format "turn failed: %s"
                 (or (gethash "stop_reason" frame)
                     (plist-get turn :message)
                     (if (eq success :false) "success=false" "stopped")))
         'error)))
    (let ((pending (gethash "pending_soft_interrupts" frame)))
      (when (numberp pending)
        (setf (jcode-emacs--session-pending-soft-interrupts session) pending)))
    (setf (jcode-emacs--session-turn session)
          (list :active nil :stopped nil :reason nil :message nil
                :success (not failed) :stop-line-inserted nil :keys nil))
    (jcode-emacs-session--refresh-ui session)))

(defun jcode-emacs-session--handle-event (session ev frame)
  "Dispatch one event EV with FRAME to SESSION."
  (cond
   ((equal ev "text_delta")
    (jcode-emacs-render-text-delta session (gethash "text" frame)
                                   (gethash "message_id" frame)))
   ((equal ev "text_done")
    (jcode-emacs-render-text-done session (gethash "message_id" frame)))
   ((equal ev "text_replace")
    (jcode-emacs-render-text-replace session (gethash "text" frame)
                                     (gethash "message_id" frame)))
   ((equal ev "reasoning_delta")
    (jcode-emacs-render-reasoning-delta session (gethash "text" frame)))
   ((equal ev "reasoning_done")
    (jcode-emacs-render-reasoning-done session (gethash "duration_secs" frame)))
   ((equal ev "history")
    (jcode-emacs-render-history session (gethash "messages" frame)))
   ((equal ev "tool_start")
    (jcode-emacs-tools-handle-start session frame))
   ((equal ev "tool_input_delta")
    (jcode-emacs-tools-handle-input-delta session frame))
   ((equal ev "tool_exec")
    (jcode-emacs-tools-handle-exec session frame))
   ((equal ev "tool_output_delta")
    (jcode-emacs-tools-handle-output-delta session frame))
   ((equal ev "tool_done")
    (jcode-emacs-tools-handle-done session frame))
   ((equal ev "background_progress")
    (jcode-emacs-tools-handle-background-progress session frame))
   ((equal ev "soft_interrupt_injected")
    (jcode-emacs-tools-handle-soft-interrupt-injected session frame))
   ((equal ev "soft_interrupts_cancelled")
    (jcode-emacs-tools-handle-soft-interrupts-cancelled session frame))
   ((equal ev "session_renamed")
    (when (fboundp 'jcode-emacs-sessions-handle-renamed)
      (jcode-emacs-sessions-handle-renamed frame)))
   ((equal ev "todo_state")
    (when (fboundp 'jcode-emacs-panels-handle-todo-state)
      (jcode-emacs-panels-handle-todo-state session frame)))
   ((equal ev "side_panel_state")
    (when (fboundp 'jcode-emacs-panels-handle-side-panel-state)
      (jcode-emacs-panels-handle-side-panel-state session frame)))
   ((equal ev "token_usage")
    (when (fboundp 'jcode-emacs-panels-handle-token-usage)
      (jcode-emacs-panels-handle-token-usage session frame)))
   ((equal ev "model_info")
    (when (fboundp 'jcode-emacs-panels-handle-model-info)
      (jcode-emacs-panels-handle-model-info session frame)))
   ((equal ev "context_cap_changed")
    (when (fboundp 'jcode-emacs-panels-handle-context-cap-changed)
      (jcode-emacs-panels-handle-context-cap-changed session frame)))
   ((equal ev "models")
    (when (fboundp 'jcode-emacs-panels-handle-models)
      (jcode-emacs-panels-handle-models session frame)))
   ((equal ev "runtime_info")
    (when (fboundp 'jcode-emacs-panels-handle-runtime-info)
      (jcode-emacs-panels-handle-runtime-info session frame))
    (when (fboundp 'jcode-emacs-info-handle-runtime-info)
      (jcode-emacs-info-handle-runtime-info session frame)))
   ((equal ev "runtime_command_result")
    (when (fboundp 'jcode-emacs-info-handle-runtime-command-result)
      (jcode-emacs-info-handle-runtime-command-result session frame)))
   ((equal ev "compacted")
    (when (fboundp 'jcode-emacs-commands-handle-compacted)
      (jcode-emacs-commands-handle-compacted session frame)))
   ((equal ev "session_status")
    (setf (jcode-emacs--session-status session) (gethash "status" frame))
    (let ((pending (gethash "pending_soft_interrupts" frame)))
      (when (numberp pending)
        (setf (jcode-emacs--session-pending-soft-interrupts session) pending)))
    (jcode-emacs-session--refresh-ui session))
   ((equal ev "connection_phase")
    (setf (jcode-emacs--session-connection-phase session) (gethash "phase" frame))
    (jcode-emacs-session--refresh-ui session))
   ((equal ev "turn_stopped")
    (jcode-emacs-session--handle-turn-stopped session frame))
   ((equal ev "turn_done")
    (jcode-emacs-session--handle-turn-done session frame))
   ((equal ev "message_accepted")
    (jcode-emacs-render-message-accepted session))
   ((equal ev "peer_user_message")
    (jcode-emacs-render-peer-user-message session (gethash "content" frame)))
   ((equal ev "error")
    (let ((message (gethash "message" frame)))
      (setf (jcode-emacs--session-last-error session) message)
      (jcode-emacs-render-insert-status
       session
       (format "%s: %s"
               (if (jcode-emacs-session--warning-message-p message)
                   "warning" "error")
               message)
       (if (jcode-emacs-session--warning-message-p message)
           'warning 'error))))
   (t nil)))

;;; Sending messages

(defun jcode-emacs-session--warning-message-p (message)
  "Return non-nil when MESSAGE describes a warning-class condition."
  (and (stringp message)
       (string-match-p
        "\\(?:rate[ -]?limit\\|too many requests\\|throttl\\|timeout\\|timed out\\|quota\\)"
        message)))

(defun jcode-emacs-session--connection-live-p (conn)
  "Return non-nil when CONN can accept outgoing frames."
  (and conn
       (or (jcode-emacs--connection-send-function conn)
           (and (jcode-emacs--connection-process conn)
                (process-live-p (jcode-emacs--connection-process conn))))))

(defun jcode-emacs-session-send-message (session content)
  "Send CONTENT as a user message on SESSION.
Inserts a queued local user bubble immediately and sends `send_message'.
Any images queued by `jcode-emacs-attach-image' are included once.
Signals an error when SESSION has no live connection."
  (let ((conn (jcode-emacs--session-connection session)))
    (unless (jcode-emacs-session--connection-live-p conn)
      (error "jcode-emacs: no live connection for session %s"
             (jcode-emacs--session-id session)))
    (let* ((images (jcode-emacs--session-pending-images session))
           (params (list (cons "session_id" (jcode-emacs--session-id session))
                         (cons "content" content))))
      (when images
        (setq params
              (append params
                      (list (cons "images"
                                  (vconcat
                                   (mapcar (lambda (pair)
                                             (vector (car pair) (cdr pair)))
                                           images)))))))
      (jcode-emacs-render-user-message session content t)
      (let ((id (jcode-emacs-protocol-request
                 conn "send_message" params
                 (lambda (frame)
                   (when (and (hash-table-p frame)
                              (equal (gethash "ev" frame) "error"))
                     (jcode-emacs-render-insert-status
                      session
                      (format "send error: %s" (gethash "message" frame))
                      'error)))
                 15)))
        (when images
          (setf (jcode-emacs--session-pending-images session) nil))
        id))))

;;; Header line

(defun jcode-emacs-session-header-line (session)
  "Return the transcript header-line string for SESSION.
Model and `working_dir' live in the input buffer header line; this line
keeps title, status, context/usage, background progress and the
paused-follow hint."
  (if (null session)
      ""
    (let* ((line (if (fboundp 'jcode-emacs-panels-header-line)
                    (jcode-emacs-panels-header-line session)
                  (let* ((status (or (jcode-emacs--session-status session) "idle"))
                         (phase (jcode-emacs--session-connection-phase session))
                         (turn (jcode-emacs--session-turn session))
                         (parts (list "jcode-emacs" status)))
                    (when phase
                      (setq parts (append parts (list phase))))
                    (when (plist-get turn :active)
                      (setq parts (append parts (list "turn active"))))
                    (when (fboundp 'jcode-emacs-tools-background-summary)
                      (let ((bg (jcode-emacs-tools-background-summary session)))
                        (when bg
                          (setq parts (append parts (list bg))))))
                    (mapconcat #'identity parts " · ")))))
      (if (and (fboundp 'jcode-emacs-render-follow-paused-p)
               (jcode-emacs-render-follow-paused-p
                (jcode-emacs--session-buffer session)))
          (concat line
                  (propertize "  ↓ 已暂停跟随（C-c j b 回到底部）"
                              'face 'jcode-emacs-warning-face))
        line))))

(defun jcode-emacs-input-header-line (session)
  "Return the input-buffer header-line string for SESSION.
Shows only the provider/model (with reasoning effort when present) and
the session `working_dir' (with a warning suffix when the directory no
longer exists).  The paused-follow hint belongs to the transcript."
  (if (null session)
      ""
    (let* ((provider (jcode-emacs--session-provider session))
           (model (jcode-emacs--session-model session))
           (effort (jcode-emacs--session-reasoning-effort session))
           (model-part (cond
                        ((and provider model)
                         (format "%s/%s" provider model))
                        (model model)
                        (t "model: -")))
           (model-part (if (and (stringp effort)
                                (not (string-empty-p effort)))
                           (format "%s (%s)" model-part effort)
                         model-part))
           (model-seg (concat
                       (propertize "◆ " 'face 'jcode-emacs-header-icon-face)
                       (propertize model-part
                                   'face 'jcode-emacs-header-name-face)))
           (dir (jcode-emacs--session-working-dir session))
           (dir-part
            (cond
             ((not (and (stringp dir) (not (string-empty-p dir)))) nil)
             ((file-directory-p dir)
              (propertize dir 'face 'jcode-emacs-link-face))
             (t
              (concat (propertize dir 'face 'jcode-emacs-warning-face)
                      (propertize " (目录不存在)"
                                  'face 'jcode-emacs-warning-face))))))
      (if dir-part
          (concat model-seg " · " dir-part)
        model-seg))))

(provide 'jcode-emacs-session)

;;; jcode-emacs-session.el ends here
