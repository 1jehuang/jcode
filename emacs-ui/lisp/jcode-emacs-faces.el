;;; jcode-emacs-faces.el --- semantic faces for jcode-emacs -*- lexical-binding: t; -*-

;; Copyright (C) 2026 jcode contributors

;; This file is part of jcode-emacs.

;;; Commentary:

;; Semantic faces mirroring the TUI style layer.  Every face inherits a
;; standard Emacs face instead of hard-coding RGB values, so light/dark
;; themes and terminal frames remain adaptive.  Glyphs are plain text
;; (Unicode) carried by these faces in the transcript, panels and header.

;;; Code:

(defgroup jcode-emacs-faces nil
  "Faces used by the jcode-emacs transcript and panels."
  :group 'jcode-emacs
  :prefix "jcode-emacs-")

(defface jcode-emacs-running-face
  '((t :inherit warning))
  "Running / in-progress status icon.
Maps to TUI `asap_color()'.")

(defface jcode-emacs-success-face
  '((t :inherit success))
  "Completed / success status icon.
Maps to TUI `success_color()'.")

(defface jcode-emacs-error-icon-face
  '((t :inherit error))
  "Failed status icon.
Maps to TUI `error_color()'.")

(defface jcode-emacs-warning-face
  '((t :inherit warning))
  "Warning / attention status text and glyphs.
Maps to TUI `warning_color()'.")

(defface jcode-emacs-pending-face
  '((t :inherit shadow))
  "Pending / cancelled status icon.
Maps to TUI `pending_color()'.")

(defface jcode-emacs-timeout-face
  '((t :inherit warning))
  "Timeout / waiting status icon.
Maps to TUI `todo_warning_color()'.")

(defface jcode-emacs-idle-face
  '((t :inherit shadow))
  "Idle / placeholder glyph.
Maps to TUI `dim_color()'.")

(defface jcode-emacs-user-prefix-face
  '((t :inherit font-lock-keyword-face))
  "User-message prefix glyph (`›').
Maps to TUI `user_color()'.")

(defface jcode-emacs-border-face
  '((t :inherit shadow))
  "Output and border glyphs (`│', `├─').
Maps to TUI `border_color()' / `dim_color()'.")

(defface jcode-emacs-link-face
  '((t :inherit link))
  "File links in tool output.
Maps to TUI `file_link_color()'.")

(defface jcode-emacs-tool-name-face
  '((t :inherit font-lock-function-name-face))
  "Tool name in tool-card headers.
Maps to TUI `tool_color()'.")

(defface jcode-emacs-diff-add-face
  '((t :inherit diff-added))
  "Added diff count / lines.
Maps to TUI `diff_add_color()'.")

(defface jcode-emacs-diff-del-face
  '((t :inherit diff-removed))
  "Removed diff count / lines.
Maps to TUI `diff_del_color()'.")

(defface jcode-emacs-header-icon-face
  '((t :inherit font-lock-keyword-face))
  "Header-line icon.
Maps to TUI `header_icon_color()'.")

(defface jcode-emacs-header-name-face
  '((t :inherit font-lock-function-name-face))
  "Header-line model name.
Maps to TUI `header_name_color()'.")

(defface jcode-emacs-header-session-face
  '((t :inherit font-lock-variable-name-face))
  "Header-line session title.
Maps to TUI `header_session_color()'.")

(defface jcode-emacs-commit-face
  '((t :inherit font-lock-constant-face))
  "Commit hash / timeline glyph.
Maps to TUI commit timeline colors.")

(defface jcode-emacs-asap-face
  '((t :inherit warning))
  "ASAP / urgent status.
Maps to TUI `asap_color()'.")

(defface jcode-emacs-info-face
  '((t :inherit font-lock-keyword-face))
  "Informational status text.
Maps to TUI `info_color()'.")

(provide 'jcode-emacs-faces)

;;; jcode-emacs-faces.el ends here
