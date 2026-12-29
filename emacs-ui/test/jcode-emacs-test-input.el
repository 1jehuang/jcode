;;; jcode-emacs-test-input.el --- M1 input area ERT tests -*- lexical-binding: t; -*-

;;; Commentary:

;; Input buffer: RET send / M-RET newline, queued bubble -> accepted
;; face on message_accepted, peer_user_message label, FIFO settlement,
;; draft preservation, and send ring navigation.

;;; Code:

(require 'ert)
(require 'cl-lib)
(require 'jcode-emacs)
(require 'jcode-emacs-test-m1-helpers)

(defun jcode-emacs-test--face-at (session needle)
  "Return the face property at the first occurrence of NEEDLE in SESSION."
  (with-current-buffer (jcode-emacs--session-buffer session)
    (goto-char (point-min))
    (should (search-forward needle nil t))
    (get-text-property (match-beginning 0) 'face)))

(defun jcode-emacs-test--input-set (ctx text)
  "Replace CTX's input buffer contents with TEXT."
  (let ((input (jcode-emacs--session-input-buffer
                (jcode-emacs-test--ctx-session ctx))))
    (with-current-buffer input
      (let ((inhibit-read-only t))
        (erase-buffer)
        (insert text)
        (goto-char (point-max))))))

(defun jcode-emacs-test--input-string (ctx)
  "Return CTX's input buffer contents."
  (with-current-buffer (jcode-emacs--session-input-buffer
                        (jcode-emacs-test--ctx-session ctx))
    (buffer-string)))

(ert-deftest jcode-emacs-test-input-send-queued-then-accepted ()
  "Send shows a queued bubble; message_accepted promotes it to user face."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-input")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test--input-set ctx "hello world")
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (jcode-emacs-input-send))
          ;; Input cleared, transcript has queued bubble.
          (should (equal (jcode-emacs-test--input-string ctx) ""))
          (should (equal (jcode-emacs-test--buffer-string session)
                         "› hello world\n"))
          (should (eq (jcode-emacs-test--face-at session "› hello world")
                      'jcode-emacs-queued-face))
          ;; send_message request captured.
          (let* ((frames (jcode-emacs-test--sent-frames-ctx ctx))
                 (frame (car frames)))
            (should (= (length frames) 1))
            (should (equal (gethash "req" frame) "send_message"))
            (should (equal (gethash "session_id" frame) "s-input"))
            (should (equal (gethash "content" frame) "hello world")))
          ;; message_accepted converts the oldest queued bubble.
          (jcode-emacs-session-route-event
           "message_accepted"
           (jcode-emacs-test--event-frame "s-input" "message_accepted" nil))
          (jcode-emacs-session-flush session)
          (should (eq (jcode-emacs-test--face-at session "› hello world")
                      'jcode-emacs-user-face))
          (should-not (jcode-emacs--session-pending-user-bubbles session))
          ;; Ring records the sent text.
          (should (equal (jcode-emacs--session-input-ring session)
                         '("hello world"))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-message-accepted-fifo ()
  "message_accepted settles queued bubbles in FIFO order."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-input")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test--input-set ctx "first")
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (jcode-emacs-input-send))
          (jcode-emacs-test--input-set ctx "second")
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (jcode-emacs-input-send))
          (should (= (length (jcode-emacs--session-pending-user-bubbles session)) 2))
          (jcode-emacs-session-route-event
           "message_accepted"
           (jcode-emacs-test--event-frame "s-input" "message_accepted" nil))
          (jcode-emacs-session-flush session)
          (should (eq (jcode-emacs-test--face-at session "› first")
                      'jcode-emacs-user-face))
          (should (eq (jcode-emacs-test--face-at session "› second")
                      'jcode-emacs-queued-face))
          (jcode-emacs-session-route-event
           "message_accepted"
           (jcode-emacs-test--event-frame "s-input" "message_accepted" nil))
          (jcode-emacs-session-flush session)
          (should (eq (jcode-emacs-test--face-at session "› second")
                      'jcode-emacs-user-face)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-peer-user-message ()
  "peer_user_message renders as an other-client user message."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-input")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-session-route-event
           "peer_user_message"
           (jcode-emacs-test--event-frame
            "s-input" "peer_user_message" '(("content" . "from another client"))))
          (jcode-emacs-session-flush session)
          (let ((text (jcode-emacs-test--buffer-string session)))
            (should (string-match-p "其他客户端输入" text))
            (should (string-match-p "from another client" text)))
          (should (eq (jcode-emacs-test--face-at session "› ")
                      'jcode-emacs-user-prefix-face)))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-newline-and-keymap ()
  "RET sends, M-RET inserts a newline, and M-p/M-n are bound."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-input")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (should (eq (key-binding (kbd "RET")) #'jcode-emacs-input-send))
            (should (eq (key-binding (kbd "M-RET")) #'jcode-emacs-input-newline))
            (should (eq (key-binding (kbd "M-p")) #'jcode-emacs-input-previous))
            (should (eq (key-binding (kbd "M-n")) #'jcode-emacs-input-next))
            (insert "line1")
            (jcode-emacs-input-newline)
            (insert "line2")
            (should (equal (buffer-string) "line1\nline2"))))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-draft-preserved-on-failure ()
  "A failed send keeps the draft in the input buffer."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-input" t)))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test--input-set ctx "keep me")
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (should-error (jcode-emacs-input-send) :type 'user-error))
          (should (equal (jcode-emacs-test--input-string ctx) "keep me")))
      (jcode-emacs-test--cleanup ctx))))

(ert-deftest jcode-emacs-test-input-ring-navigation ()
  "M-p/M-n walk the send ring and restore the current draft."
  (let ((ctx (jcode-emacs-test--new-session-ctx "s-input")))
    (unwind-protect
        (let ((session (jcode-emacs-test--ctx-session ctx)))
          (jcode-emacs-test--input-set ctx "one")
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (jcode-emacs-input-send))
          (jcode-emacs-test--input-set ctx "two")
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (jcode-emacs-input-send))
          (jcode-emacs-test--input-set ctx "draft text")
          (with-current-buffer (jcode-emacs--session-input-buffer session)
            (jcode-emacs-input-previous)
            (should (equal (buffer-string) "two"))
            (jcode-emacs-input-previous)
            (should (equal (buffer-string) "one"))
            (jcode-emacs-input-next)
            (should (equal (buffer-string) "two"))
            (jcode-emacs-input-next)
            (should (equal (buffer-string) "draft text"))))
      (jcode-emacs-test--cleanup ctx))))

(provide 'jcode-emacs-test-input)

;;; jcode-emacs-test-input.el ends here
