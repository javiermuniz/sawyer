// One configured provider, one source session, and one fork. Requests are sequential.
module admission_protocol {
  const fault: str
  var readOnly: bool
  var auth: bool
  var saved: Set[str]
  var live: Set[str]
  var reply: str
  // Count process starts for the last request, not the number of live processes.
  var starts: int
  var before: {auth: bool, saved: Set[str], live: Set[str]}
  var taken: {tag: str, value: {op: str, servers: str}}
  pure def tag(t, o, s) = {tag:t, value:{op:o, servers:s}}
  action Begin(ro: bool): bool = all {
    readOnly'=ro, auth'=true, saved'=Set(), live'=Set(), reply'="ok", starts'=0,
    before'={auth:true,saved:Set(),live:Set()}, taken'=tag("Begin", if (ro) "restricted" else "normal", "none"),
  }
  action Request(o: str, s: str): bool = {
    val opening = Set("new","resume","fork").contains(o)
    val slot = if (o == "fork") "child" else "source"
    val permitted = s == "none" or ((not(readOnly) or fault == "policy") and (s == "exact" or fault == "trust"))
    val known = saved.contains("source") or o == "new"
    val ok = if (opening) (auth or fault == "auth") and permitted and known and not(live.contains(slot)) else true
    all {
      // Do not allocate a second source or fork identity.
      o != "new" or not(saved.contains("source")), o != "fork" or not(saved.contains("child")),
      opening or s == "none", o != "close" or live.contains("source"),
      before'={auth:auth,saved:saved,live:live}, taken'=tag("Request",o,s), readOnly'=readOnly,
      auth'=if (o == "logout") false else if (o == "authenticate") true else auth,
      reply'=if (ok) "ok" else if (not(auth)) "auth" else "invalid",
      starts'=if (opening and s != "none" and (ok or fault == "early")) 1 else 0,
      saved'=if (opening and ok) saved.union(Set(slot)) else saved,
      live'=if (opening and ok) live.union(Set(slot)).exclude(if (o == "fork" and fault == "steal") Set("source") else Set())
            else if (o == "close") live.exclude(Set("source")) else live,
    }
  }
  action init = nondet ro = Bool.oneOf()
    Begin(ro)
  action step = nondet o = Set("new","resume","fork","close","logout","authenticate").oneOf()
    nondet s = Set("none","exact","mixed").oneOf()
    Request(o,s)
  val Safe = {
    val o = taken.value.op
    val s = taken.value.servers
    val opening = Set("new","resume","fork").contains(o)
    val target = if (o == "fork") "child" else "source"
    val invalid = (s != "none" and (readOnly or s != "exact")) or before.live.contains(target) or
                  (o != "new" and not(before.saved.contains("source")))
    val expected = if (opening and not(before.auth)) "auth" else if (opening and invalid) "invalid" else "ok"
    all {
      reply == expected,
      starts == (if (opening and reply == "ok" and s == "exact") 1 else 0),
      saved == (if (opening and reply == "ok") before.saved.union(Set(target)) else before.saved),
      live == (if (opening and reply == "ok") before.live.union(Set(target)) else if (o == "close") before.live.exclude(Set("source")) else before.live),
      auth == (if (o == "logout") false else if (o == "authenticate") true else before.auth),
    }
  }
}
module acp_admission {
  import admission_protocol(fault="none").*
  run lifecycleTest = Begin(false).then(Request("resume","exact")).then(Request("new","none"))
    .then(Request("resume","exact")).then(Request("fork","mixed")).then(Request("fork","exact"))
    .then(Request("close","none")).then(Request("logout","none")).then(Request("resume","exact"))
    .then(Request("authenticate","none")).then(Request("resume","mixed")).then(Request("resume","exact"))
    .expect(Safe and live == Set("child","source") and starts == 1)
  run authTest = Begin(false).then(Request("logout","none")).then(Request("new","exact"))
    .then(Request("resume","none")).then(Request("fork","exact")).then(Request("authenticate","none"))
    .then(Request("new","exact")).expect(Safe and starts == 1)
  run policyTest = Begin(true).then(Request("new","exact")).then(Request("new","none"))
    .then(Request("fork","exact")).then(Request("close","none")).then(Request("resume","exact"))
    .then(Request("resume","none")).expect(Safe and live == Set("source") and starts == 0)
  run trustTest = Begin(false).then(Request("new","mixed")).then(Request("new","exact"))
    .expect(Safe and starts == 1)
}
module admission_auth {
  import admission_protocol(fault="auth").*
  run bypassTest = Begin(false).then(Request("logout","none")).then(Request("new","exact")).expect(not(Safe))
}
module admission_policy {
  import admission_protocol(fault="policy").*
  run restrictedTest = Begin(true).then(Request("new","exact")).expect(not(Safe))
}
module admission_trust {
  import admission_protocol(fault="trust").*
  run partialTrustTest = Begin(false).then(Request("new","mixed")).expect(not(Safe))
}
module admission_early {
  import admission_protocol(fault="early").*
  run prematureStartTest = Begin(false).then(Request("new","mixed")).expect(not(Safe) and reply == "invalid" and starts == 1)
}
module admission_steal {
  import admission_protocol(fault="steal").*
  run displaceTest = Begin(false).then(Request("new","none")).then(Request("fork","none")).expect(not(Safe))
}
