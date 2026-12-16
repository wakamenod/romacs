;;; romacs-mcp-arguments.el --- Reading tool arguments, and refusing them -*- lexical-binding: t; -*-

;; SPDX-License-Identifier: GPL-3.0-or-later
;; Maintainer: Thanos Apollo <public@thanosapollo.org>

;;; Commentary:

;; A tool call naming an argument its schema does not take is refused,
;; never run with the argument dropped (romacs-mcp.el `romacs-mcp--arguments').
;; The refusal says what to send instead: a close field when one is near,
;; else the fields taken.  A client whose tool list came from another build
;; or an earlier session of the server sends fields that list shows and
;; this server lacks, so with no close field the refusal also names the
;; running server and says to reconnect the client.

;;; Code:

(require 'cl-lib)
(require 'subr-x)

(defun romacs-mcp-arg (arguments name)
  "ARGUMENTS' NAME, JSON null as nil."
  (let ((value (gethash name arguments)))
    (unless (eq value :null) value)))

(defconst romacs-mcp--argument-aliases
  '(("log" . "output") ("logFile" . "output"))
  "Names to suggest for unknown arguments when the schema has the suggested field.")

(defun romacs-mcp--argument-suggestion (key properties)
  "Suggest a field for unknown KEY from the schema's PROPERTIES."
  (let* ((alias (cdr (assoc key romacs-mcp--argument-aliases)))
         (nested (cl-loop for name being the hash-keys of properties using (hash-values property)
                          for fields = (and (hash-table-p property) (gethash "properties" property))
                          when (and (hash-table-p fields) (gethash key fields))
                          collect (concat name "." key))))
    (cond ((and alias (gethash alias properties)) alias)
          (nested (unless (cdr nested) (car nested)))
          (t (cl-loop with best
                      with nearest = (1+ (min 2 (/ (length key) 3)))
                      for name being the hash-keys of properties
                      for distance = (string-distance key name)
                      if (< distance nearest) do (setq best name nearest distance)
                      else if (= distance nearest) do (setq best nil)
                      finally return best)))))

(defun romacs-mcp--stale-schema-text (key server)
  "What a refusal of KEY adds for a client whose tool list is not SERVER's,
SERVER a description of the running server."
  (format " If your tool list shows %s, it is not this server's: this Romacs (%s) is another build \
or session than the one your MCP client listed its tools from. Reconnect the client to reload them."
          key server))

(defun romacs-mcp--unknown-argument (key properties server)
  "Explain unknown KEY and name a suggestion or the schema's PROPERTIES.
With no suggestion, say that a tool list showing KEY is stale, naming
SERVER, a description of the running server."
  (let ((wrong (format "Unknown argument: %s" key)))
    (if-let* ((suggestion (romacs-mcp--argument-suggestion key properties)))
        (format "%s. Did you mean %s?" wrong suggestion)
      (concat (if (hash-table-empty-p properties)
                  (concat wrong ". This tool takes no arguments.")
                (format "%s. Accepted fields: %s." wrong
                        (string-join (sort (hash-table-keys properties) #'string<) ", ")))
              (romacs-mcp--stale-schema-text key server)))))

(provide 'romacs-mcp-arguments)
;;; romacs-mcp-arguments.el ends here
