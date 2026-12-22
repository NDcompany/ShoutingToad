# Security

Please report security problems privately, not in a public issue: write to contact@ndcompany.in with "ShoutingToad security" in the subject. Say which version and system you use, what happens, and how to reproduce it.

Examples: a crawled page that can make ShoutingToad run code, write outside its output folder, or put active content in a report.

Fixes go into the next release, so please check that the problem is still there in the [latest version](https://github.com/NDcompany/ShoutingToad/releases/latest) first.

Every release file is built by GitHub Actions from the tagged source. To check that a file you downloaded came from there:

```shell
gh attestation verify <file> --repo NDcompany/ShoutingToad
```
