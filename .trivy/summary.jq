def require(condition):
  if condition then . else error("invalid Trivy report") end;

def nonempty_string: type == "string" and length > 0;

def valid_result:
  (.Target | nonempty_string) and
  (if .Class == "lang-pkgs" then (.Packages | type == "array" and length > 0)
   elif .Class == "os-pkgs" then true
   elif $scan == "secrets" then .Class == "secret" and (.Secrets | type == "array")
   else .Class == "config" end);

def ids(field; key):
  if has(field) then
    .[field] | require(type == "array") | .[] | .[key]
    | require(type == "string" and test("\\A[A-Za-z0-9][A-Za-z0-9_.:/-]*\\z"))
  else empty end;

def manifests:
  ["Cargo.lock", "package-lock.json", "frontend/web/package-lock.json", "e2e/package-lock.json"] as $required
  | [.[] | select(.Class == "lang-pkgs") | .Target]
  | unique | require(($required - .) == []);

require(length == 1) | .[0]
| require(.SchemaVersion == 2 and .Trivy.Version == $version and (.ArtifactName | nonempty_string)
          and (.ArtifactType == "repository" or .ArtifactType == "filesystem"))
# Trivy v0.76.1 omits Results when a scan has no result rows.
| if $scan == "secrets" and (has("Results") | not) then [] else .Results end
| require(type == "array")
| map(require(valid_result))
| {
    manifests: (if $scan == "vulnerabilities" then manifests else [] end),
    counts: ([.[] | ids("Vulnerabilities"; "VulnerabilityID"), ids("Misconfigurations"; "ID"), ids("Secrets"; "RuleID")]
             | group_by(.) | map({id: .[0], count: length}))
  }
