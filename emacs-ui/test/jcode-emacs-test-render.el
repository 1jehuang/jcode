;;; jcode-emacs-test-render.el --- M1 streaming/render/session ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Fixture replay for streaming text, reasoning, rollback, failed turns,
;; history rebuilds (tool rows + response_stats), history performance and
;; idempotency, the 10k-frame queue path, and the session/turn FSM.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(ert-deftest jcode-emacs-test-render-streaming-fixture ()
  "Replay stream.ndjson: text order, coalesced deltas, folded reasoning."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s1")))
    (unwind-protect
        (progn
          (jcode-emacs-test--feed-fixture ctx "stream.ndjson")
          (jcode-emacs-session-flush (jcode-emacs-test--ctx-session ctx))
          (let* ((session (jcode-emacs-test--ctx-session ctx))
                 (buffer (jcode-emacs--session-buffer session)))
            (should (equal (jcode-emacs-test--buffer-string session)
                           "Hello\n▸ 思考过程 · 1 行\nstep by step\nAnswer\n"))
            (should (= (length (jcode-emacs--session-messages session)) 2))
            (should (equal (jcode-emacs--session-status session) "idle"))
            (with-current-buffer buffer
              (let ((folds (cl-remove-if-not
                            (lambda (ov) (overlay-get ov 'jcode-emacs-fold))
                            (overlays-in (point-min) (point-max)))))
                (should (= (length folds) 1))
                (let ((ov (car folds)))
                  (should (overlay-get ov 'invisible))
                  (should (equal (buffer-substring-no-properties
                                  (overlay-start ov) (overlay-end ov))
                                 "step by step"))
                  ;; TAB toggles the fold from the reasoning header line.
                  (goto-char (point-min))
                  (search-forward "▸ 思考过程")
                  (jcode-emacs-chat-toggle-fold)
                  (should-not (overlay-get ov 'invisible))
                  (jcode-emacs-chat-toggle-fold)
                  (should (overlay-get ov 'invisible)))))
            ;; turn_done(success=true) finalizes the turn and keeps text.
            (should-not (jcode-emacs-session-turn-active-p session))
            (should (eq (plist-get (jcode-emacs--session-turn session) :success) t))
            ;; The two text_delta frames coalesced into one "Hello" block.
            (should (string-match-p "Hello" (jcode-emacs-test--buffer-string session)))
            (should-not (string-match-p "\nHel\n" (jcode-emacs-test--buffer-string session)))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-render-turn-failed-discards-assistant ()
  "turn_done.success=false leaves no assistant text and shows an error line."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s1")))
    (unwind-protect
        (progn
          (jcode-emacs-test--feed-fixture ctx "turn-failed.ndjson")
          (let ((session (jcode-emacs-test--ctx-session ctx)))
            (jcode-emacs-session-flush session)
            (let ((text (jcode-emacs-test--buffer-string session)))
              (should-not (string-match-p "partial answer" text))
              (should (string-match-p "turn failed" text))
              (should (string-match-p "error" text)))
            (should (eq (plist-get (jcode-emacs--session-turn session) :success) nil))
            (should-not (jcode-emacs-session-turn-active-p session))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-render-turn-stopped-no-assistant ()
  "turn_stopped + turn_done(false) discards text and reports one stop line."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s1")))
    (unwind-protect
        (progn
          (jcode-emacs-test--feed-fixture ctx "turn-stopped.ndjson")
          (let ((session (jcode-emacs-test--ctx-session ctx)))
            (jcode-emacs-session-flush session)
            (let ((text (jcode-emacs-test--buffer-string session)))
              (should-not (string-match-p "oops" text))
              (should (string-match-p "turn stopped: stopped by user" text))
              (should (= (jcode-emacs-test--count "turn stopped" text) 1))
              (should-not (string-match-p "turn failed" text)))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-render-text-replace-and-retract ()
  "text_replace replaces rendered text after text_done; empty retracts."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s1")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test--feed-text
           ctx
           (concat
            "{\"v\":1,\"ev\":\"text_delta\",\"session_id\":\"s1\",\"text\":\"draft\",\"message_id\":\"m1\"}\n"
            "{\"v\":1,\"ev\":\"text_done\",\"session_id\":\"s1\",\"message_id\":\"m1\"}\n"
            "{\"v\":1,\"ev\":\"text_replace\",\"session_id\":\"s1\",\"text\":\"final\",\"message_id\":\"m1\"}\n"))
          (jcode-emacs-session-flush session)
          (should (equal (jcode-emacs-test--buffer-string session) "final\n"))
          ;; Empty replacement retracts the message even after text_done.
          (jcode-emacs-test--feed-text
           ctx
           "{\"v\":1,\"ev\":\"text_replace\",\"session_id\":\"s1\",\"text\":\"\",\"message_id\":\"m1\"}\n")
          (jcode-emacs-session-flush session)
          (should (equal (jcode-emacs-test--buffer-string session) ""))
          (should-not (string-match-p "final" (jcode-emacs-test--buffer-string session))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-render-text-replace-targets-message-id ()
  "text_replace with message_id only changes the matching assistant block."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s1")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test--feed-text
           ctx
           (concat
            "{\"v\":1,\"ev\":\"text_delta\",\"session_id\":\"s1\",\"text\":\"one\",\"message_id\":\"m1\"}\n"
            "{\"v\":1,\"ev\":\"text_done\",\"session_id\":\"s1\",\"message_id\":\"m1\"}\n"
            "{\"v\":1,\"ev\":\"text_delta\",\"session_id\":\"s1\",\"text\":\"two\",\"message_id\":\"m2\"}\n"
            "{\"v\":1,\"ev\":\"text_done\",\"session_id\":\"s1\",\"message_id\":\"m2\"}\n"
            "{\"v\":1,\"ev\":\"text_replace\",\"session_id\":\"s1\",\"text\":\"ONE\",\"message_id\":\"m1\"}\n"))
          (jcode-emacs-session-flush session)
          (should (equal (jcode-emacs-test--buffer-string session) "ONE\ntwo\n")))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-render-history-fixture ()
  "History rebuild renders user/assistant/tool/system and response_stats."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s1")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test--feed-fixture ctx "history.ndjson")
          (jcode-emacs-session-flush session)
          (should (equal (jcode-emacs-test--buffer-string session)
                         (concat "› hi\n"
                                 "hello there\n"
                                 "[usage] input=10 output=3 duration=1.50s\n"
                                 "▸ [tool read ✓ done · {\"path\":\"x\"} · 1 行 · 13 B] （TAB 展开）\n"
                                 "│ file contents\n"
                                 "[system] note\n")))
          (let ((imenu (with-current-buffer (jcode-emacs--session-buffer session)
                         (jcode-emacs-chat-mode--imenu))))
            (should (= (length imenu) 2))
            (should (string-match-p "User: hi" (car (nth 0 imenu))))
            (should (string-match-p "Assistant: hello there" (car (nth 1 imenu))))
            (should (integerp (cdr (nth 0 imenu))))
            (should (>= (cdr (nth 0 imenu)) 1))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-render-history-idempotent ()
  "Repeated history frames replace rather than duplicate messages."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s1")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test--feed-fixture ctx "history.ndjson")
          (jcode-emacs-session-flush session)
          (let ((first (jcode-emacs-test--buffer-string session)))
            (jcode-emacs-test--feed-fixture ctx "history.ndjson")
            (jcode-emacs-session-flush session)
            (should (equal (jcode-emacs-test--buffer-string session) first))
            (should (= (jcode-emacs-test--count "hello there" first) 1))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-render-history-10k-performance ()
  "Ten thousand history messages render in under two seconds."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s1")))
    (unwind-protect
        (let* ((session (jcode-emacs-test--ctx-session ctx))
               (messages
                (let (list)
                  (dotimes (i 10000)
                    (let ((msg (make-hash-table :test 'equal)))
                      (puthash "role" (if (cl-evenp i) "user" "assistant") msg)
                      (puthash "content" (format "u-%d" i) msg)
                      (push msg list)))
                  (nreverse list)))
               (frame (jcode-emacs-test--event-frame
                       "s1" "history" (list (cons "messages" messages))))
               (start nil)
               (elapsed nil))
          (jcode-emacs-session-route-event "history" frame)
          (setq start (float-time))
          (jcode-emacs-session-flush session)
          (setq elapsed (- (float-time) start))
          (should (< elapsed 2.0))
          (let ((text (jcode-emacs-test--buffer-string session)))
            (should (= (jcode-emacs-test--count "\n" text) 10000))
            (should (string-match-p "u-0" text))
            (should (string-match-p "u-9999" text))
            ;; Replaying the same history is idempotent and still one copy.
            (jcode-emacs-session-route-event "history" frame)
            (jcode-emacs-session-flush session)
            (should (equal (jcode-emacs-test--buffer-string session) text))
            (should (= (jcode-emacs-test--count "u-0\n" text) 1))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-session-10k-stream-nonblocking ()
  "Ten thousand streaming frames queue cheaply without blocking input."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-stream")))
    (unwind-protect
        (let* ((session (jcode-emacs-test--ctx-session ctx))
               (input (jcode-emacs--session-input-buffer session))
               (enqueue-start (float-time))
               (enqueue-elapsed nil)
               (flush-start nil)
               (flush-elapsed nil))
          (dotimes (_ 10000)
            (let ((frame (jcode-emacs-test--event-frame
                          "s-stream" "text_delta"
                          '(("text" . "x") ("message_id" . "m1")))))
              (jcode-emacs-session-route-event "text_delta" frame)))
          (setq enqueue-elapsed (- (float-time) enqueue-start))
          (should (< enqueue-elapsed 2.0))
          ;; Input remains usable before the queue is flushed.
          (with-current-buffer input
            (insert "draft text")
            (should (equal (buffer-string) "draft text")))
          (should (equal (jcode-emacs-test--buffer-string session) ""))
          (setq flush-start (float-time))
          (jcode-emacs-session-flush session)
          (setq flush-elapsed (- (float-time) flush-start))
          (should (< flush-elapsed 2.0))
          (should (equal (jcode-emacs-test--buffer-string session)
                         (concat (make-string 10000 ?x) "\n"))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-session-status-and-header-line ()
  "session_status/connection_phase/turn state update the header line."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-status")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-session-route-event
           "session_status"
           (jcode-emacs-test--event-frame "s-status" "session_status"
                                          '(("status" . "busy"))))
          (jcode-emacs-session-route-event
           "connection_phase"
           (jcode-emacs-test--event-frame "s-status" "connection_phase"
                                          '(("phase" . "streaming"))))
          (jcode-emacs-session-flush session)
          (should (equal (jcode-emacs--session-status session) "busy"))
          (should (equal (jcode-emacs--session-connection-phase session) "streaming"))
          (let ((header (jcode-emacs-session-header-line session)))
            (should (string-match-p "busy" header))
            (should (string-match-p "streaming" header)))
          (jcode-emacs-session-route-event
           "text_delta"
           (jcode-emacs-test--event-frame "s-status" "text_delta"
                                          '(("text" . "hi") ("message_id" . "m1"))))
          (jcode-emacs-session-flush session)
          (should (jcode-emacs-session-turn-active-p session))
          (should (string-match-p "turn active"
                                  (jcode-emacs-session-header-line session)))
          (jcode-emacs-session-route-event
           "turn_done"
           (jcode-emacs-test--event-frame "s-status" "turn_done"
                                          '(("success" . t))))
          (jcode-emacs-session-flush session)
          (should-not (jcode-emacs-session-turn-active-p session)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-chat-mode-tab-folds ()
  "Pressing TAB in a chat buffer actually toggles the reasoning fold."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s1")))
    (unwind-protect
        (progn
          (jcode-emacs-test--feed-fixture ctx "stream.ndjson")
          (let* ((session (jcode-emacs-test--ctx-session ctx))
                 (buffer (jcode-emacs--session-buffer session)))
            (jcode-emacs-session-flush session)
            (with-current-buffer buffer
              (should (eq major-mode 'jcode-chat-mode))
              (should (eq (current-local-map) jcode-chat-mode-map))
              (should (eq (key-binding (kbd "TAB"))
                          #'jcode-emacs-chat-toggle-fold))
              (let ((overlay (cl-find-if
                              (lambda (ov) (overlay-get ov 'jcode-emacs-fold))
                              (overlays-in (point-min) (point-max)))))
                (should overlay)
                (should (overlay-get overlay 'invisible))
                (goto-char (point-min))
                (search-forward "▸ 思考过程")
                ;; Dispatch the key binding that TAB resolves to.
                (call-interactively (key-binding (kbd "TAB")))
                (should-not (overlay-get overlay 'invisible))
                (call-interactively (key-binding (kbd "TAB")))
                (should (overlay-get overlay 'invisible))))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-chat-mode-basics ()
  "Transcript buffers use jcode-chat-mode, are read-only, and have a header."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-mode")))
    (unwind-protect
        (with-current-buffer (jcode-emacs--session-buffer
                              (jcode-emacs-test--ctx-session ctx))
          (should (eq major-mode 'jcode-chat-mode))
          (should buffer-read-only)
          (should header-line-format)
          (should (eq imenu-create-index-function
                      #'jcode-emacs-chat-mode--imenu)))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-render)

;;; jcode-emacs-test-render.el ends here
