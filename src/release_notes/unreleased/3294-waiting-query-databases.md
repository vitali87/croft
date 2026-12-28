fix: "CodeQL: Delete Unused Databases" keeps a database that a waiting query is for. When one of several databases is removed while the CodeQL CLI downloads, the query still runs on the others.
