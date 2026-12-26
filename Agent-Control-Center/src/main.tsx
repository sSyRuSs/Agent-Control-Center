import React, { useEffect, useMemo, useState } from 'react';
import { createRoot } from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { Activity, ArrowRight, BookOpenCheck, Bot, Braces, CheckCircle2, CircleAlert, Clock3, Code2, Database, FileCode2, FilePenLine, FlaskConical, GitBranch, Layers3, Menu, Microscope, Moon, PanelLeftClose, Radio, Search, ShieldCheck, SlidersHorizontal, Smartphone, Sun, Terminal, UserRoundCog, Zap } from 'lucide-react';
import './style.css';
import './research.css';
import './workflow-activity.css';
import { ModelSettings } from './ModelSettings';
import { WorkflowPage } from './WorkflowPage';
import { ActivityPage } from './ActivityPage';
import { AutopilotPage } from './AutopilotPage';
import { activityKindLabel, groupAdjacentActivity, providerLabel } from './activity-logic.js';
import { latestEvidence, lifecycleLabel, statusPresentation, validTime } from './agent-observation.js';

type Status = 'idle'|'working'|'waiting'|'blocked'|'failed'|'done';
type Team = 'software'|'research';
type ProviderFilter = 'all'|'codex'|'antigravity';
type ProviderStatus = {provider:string;label:string;connected:boolean;source:string};
type TokenTotals = {input:number;output:number};
type Agent = {team:Team;role:string;provider?:string;threadId:string;model:string;status:Status;statusObservedAt?:string;statusSource?:string;task:string;detail:string;currentFile:string;command:string;startedAt:string;updatedAt:string;inputTokens:number;outputTokens:number;tokensObserved:boolean;workspace:string};
type Event = {id:number;at:string;role:string;provider?:string;kind:string;text:string;threadId?:string};
type ResearchMetrics = {workspace:string;papersFound:number;papersScreened:number;papersIncluded:number;datasets:number;experimentsComplete:number;sectionsComplete:number;sectionsTotal:number;citationsVerified:number;citationsUnverified:number;citationsBroken:number;reviewStatus:string};
type Snapshot = {connection:string;source:string;providers?:ProviderStatus[];agents:Agent[];agentsByProvider?:Record<string,Agent[]>;activity:Event[];research:ResearchMetrics;totalInput:number;totalOutput:number;tokensByProvider?:Record<string,TokenTotals>;updatedAt:number};

const softwareRoles = ['Planner','Coder','Mobile Dev','Tester','Reviewer'];
const researchRoles = ['Research Lead','Literature Researcher','Data & Evidence','Methodology Scientist','Experiment Engineer','Paper Writer','Academic Reviewer'];
const allRoles = [...softwareRoles,...researchRoles];
const icons:Record<string,React.ComponentType<{size?:number}>>={Planner:Layers3,Coder:Code2,'Mobile Dev':Smartphone,Tester:CheckCircle2,Reviewer:Search,'Research Lead':UserRoundCog,'Literature Researcher':BookOpenCheck,'Data & Evidence':Database,'Methodology Scientist':Microscope,'Experiment Engineer':FlaskConical,'Paper Writer':FilePenLine,'Academic Reviewer':ShieldCheck};
const rm:ResearchMetrics={workspace:'',papersFound:0,papersScreened:0,papersIncluded:0,datasets:0,experimentsComplete:0,sectionsComplete:0,sectionsTotal:0,citationsVerified:0,citationsUnverified:0,citationsBroken:0,reviewStatus:'NOT_REVIEWED'};
const empty: Snapshot = {connection:'connecting',source:'Codex + Antigravity local session events',providers:[],agents:allRoles.map((role,i)=>({team:i<softwareRoles.length?'software':'research',role,provider:'',threadId:'',model:'',status:'idle',task:'',detail:'',currentFile:'',command:'',startedAt:'',updatedAt:'',inputTokens:0,outputTokens:0,tokensObserved:false,workspace:''})),activity:[],research:rm,totalInput:0,totalOutput:0,updatedAt:0};
const fmt = (n:number) => Intl.NumberFormat('en-US',{notation:n>=10000?'compact':'standard',maximumFractionDigits:1}).format(n);
const tokenDisplay = (agent:Agent) => agent.tokensObserved ? `${fmt(agent.inputTokens+agent.outputTokens)} tokens` : agent.status==='idle' ? '—' : 'Tokens unavailable';
const modelDisplay = (agent:Agent) => agent.model || (agent.threadId || agent.status!=='idle' ? 'Model unavailable in local log' : 'Model appears when a session starts');
const time = (s:string) => validTime(s)===null ? 'Unavailable' : new Date(s).toLocaleTimeString('vi-VN',{hour:'2-digit',minute:'2-digit',second:'2-digit'});
const readPreference = <T,>(key:string, fallback:T):T => {
  try {
    const value=localStorage.getItem(key);
    return value===null?fallback:JSON.parse(value) as T;
  } catch { return fallback; }
};

function RuntimeTicker({ agent }: { agent: Agent }) {
  const [, setTick] = useState(0);
  const isLive = statusPresentation(agent).isRecentlyWorking;
  useEffect(() => {
    if (!isLive) return;
    const timer = window.setInterval(() => setTick(x => x + 1), 1000);
    return () => window.clearInterval(timer);
  }, [isLive, agent.startedAt, agent.statusObservedAt, agent.status]);
  return <span title="No recent event does not prove that a long command stopped."><Clock3 size={13}/>{lifecycleLabel(agent)}</span>;
}

function App(){
  const [data,setData]=useState<Snapshot>(empty);
  const [error,setError]=useState('');
  const [theme,setTheme]=useState<'dark'|'light'>(()=>readPreference('agent-control-theme',window.matchMedia?.('(prefers-color-scheme: light)').matches?'light':'dark'));
  const [sidebarCollapsed,setSidebarCollapsed]=useState(()=>readPreference('agent-control-sidebar-collapsed',window.matchMedia?.('(max-width: 760px)').matches??false));
  const [team,setTeam]=useState<Team>('software');
  const [providerFilter,setProviderFilter]=useState<ProviderFilter>('all');
  const [view,setView]=useState<'overview'|'workflow'|'activity'|'settings'|'autopilot'>('overview');
  const [activityRole,setActivityRole]=useState('');
  const [filter,setFilter]=useState('all');
  const [query,setQuery]=useState('');

  useEffect(()=>{
    let alive=true;
    invoke<Snapshot>('get_snapshot').then(x=>{if(alive)setData(x)}).catch(e=>setError(String(e)));
    const unlisten=listen<Snapshot>('monitor-update',e=>{if(alive){setData(e.payload);setError('')}});
    return()=>{alive=false;unlisten.then(f=>f())};
  },[]);
  useEffect(()=>{document.documentElement.style.colorScheme=theme;try{localStorage.setItem('agent-control-theme',JSON.stringify(theme))}catch{}},[theme]);
  useEffect(()=>{try{localStorage.setItem('agent-control-sidebar-collapsed',JSON.stringify(sidebarCollapsed))}catch{}},[sidebarCollapsed]);

  const scopedRoster = useMemo(() => {
    if (providerFilter === 'all') return data.agents;
    const byProvider = data.agentsByProvider?.[providerFilter];
    if (byProvider) return byProvider;
    return data.agents.filter(a => (a.provider || 'codex') === providerFilter);
  }, [data.agents, data.agentsByProvider, providerFilter]);

  const agents=useMemo(()=>scopedRoster.filter(a=>a.team===team),[scopedRoster,team]);
  const roleSet=useMemo(()=>new Set(agents.map(a=>a.role)),[agents]);
  const scopedEvents=useMemo(()=>data.activity.filter(e=>roleSet.has(e.role)&&(providerFilter==='all'||(e.provider||'codex')===providerFilter)),[data.activity,roleSet,providerFilter]);
  const activity=useMemo(()=>scopedEvents.filter(e=>(filter==='all'||e.role===filter)&&(`${e.text} ${e.role} ${e.kind} ${e.provider||''}`).toLowerCase().includes(query.toLowerCase())),[scopedEvents,filter,query]);
  const activityGroups=useMemo(()=>groupAdjacentActivity(activity),[activity]);
  const working=agents.filter(agent=>statusPresentation(agent).isRecentlyWorking).length;
  const tokenTotals = providerFilter === 'all'
    ? { input: data.totalInput, output: data.totalOutput }
    : (data.tokensByProvider?.[providerFilter] ?? { input: 0, output: 0 });
  const input = tokenTotals.input;
  const output = tokenTotals.output;
  const connectedProviders = (data.providers || []).filter(p => p.connected).map(p => p.label);
  const selectTeam=(next:Team)=>{setTeam(next);setFilter('all');setView('overview')};
  const showProviderFilter = view === 'overview' || view === 'workflow' || view === 'activity';

  return <div className={`app ${theme} ${sidebarCollapsed?'sidebar-collapsed':''}`}>
    <aside className="sidebar" aria-label="Primary navigation">
      <div className="brand"><div className="brandmark"><Braces size={22}/></div><div className="brand-copy"><b>AGENT<span>CTRL</span></b><small>CONTROL CENTER</small></div><button className="sidebar-toggle" aria-label="Collapse sidebar" title="Collapse sidebar" onClick={()=>setSidebarCollapsed(true)}><PanelLeftClose size={17}/></button></div>
      <div className="side-label">TEAM PROFILE</div>
      <button title="Software Team" className={`team-nav ${team==='software'?'active':''}`} onClick={()=>selectTeam('software')}><Code2 size={17}/><span>Software Team<small>{softwareRoles.length} roles</small></span></button>
      <button title="Research Team" className={`team-nav ${team==='research'?'active':''}`} onClick={()=>selectTeam('research')}><Microscope size={17}/><span>Research Team<small>7 roles</small></span></button>
      <div className="side-label section-gap">WORKSPACE</div>
      <button title="Overview" className={`nav nav-button ${view==='overview'?'active':''}`} onClick={()=>setView('overview')}><Activity size={17}/><span className="nav-copy">Overview</span> {view==='overview'&&<span className="nav-active-dot"/>}</button>
      <button title="Workflow" className={`nav nav-button ${view==='workflow'?'active':''}`} onClick={()=>setView('workflow')}><GitBranch size={17}/><span className="nav-copy">Workflow</span> {view==='workflow'&&<span className="nav-active-dot"/>}</button>
      <button title="Activity log" className={`nav nav-button ${view==='activity'?'active':''}`} onClick={()=>setView('activity')}><Terminal size={17}/><span className="nav-copy">Activity log</span> {view==='activity'&&<span className="nav-active-dot"/>}</button>
      {team==='software'&&<button title="Autopilot V2" className={`nav nav-button ${view==='autopilot'?'active':''}`} onClick={()=>setView('autopilot')}><Bot size={17}/><span className="nav-copy">Autopilot V2</span> {view==='autopilot'&&<span className="nav-active-dot"/>}</button>}
      <button title="Model settings" className={`nav nav-button ${view==='settings'?'active':''}`} onClick={()=>{setTeam('software');setView('settings')}}><SlidersHorizontal size={17}/><span className="nav-copy">Model settings</span> {view==='settings'&&<span className="nav-active-dot"/>}</button>
      <div className="side-spacer"/>
      <div className="source-box">
        <div className="source-head"><span className={`connection-dot ${data.connection}`}/><b>{error?'Connection error':data.connection==='connected'?(connectedProviders.length?`${connectedProviders.join(' + ')} connected`:'Monitor connected'):'Connecting to local logs'}</b></div>
        <p>{error||data.source}</p>
        <div className="source-meta">LOCAL MONITOR · CODEX + ANTIGRAVITY</div>
      </div>
      <div className="sidebar-foot">AGENT CONTROL CENTER <span>v0.3.0</span></div>
    </aside>
    <main>
      <header className="topbar">
        <div className="topbar-start"><button className="icon-btn menu-button" aria-label={sidebarCollapsed?'Open sidebar':'Collapse sidebar'} title={sidebarCollapsed?'Open sidebar':'Collapse sidebar'} onClick={()=>setSidebarCollapsed(value=>!value)}><Menu size={18}/></button><div className="crumb">Profiles <span>/</span> <strong>{view==='autopilot'?'Autopilot V2':view==='settings'?'Model settings':view==='workflow'?'Workflow':view==='activity'?'Activity log':team==='research'?'Research Team':'Software Team'}</strong></div></div>
        <div className="top-actions">
          {showProviderFilter&&<div className="provider-switch" role="group" aria-label="Filter provider">
            {(['all','codex','antigravity'] as ProviderFilter[]).map(option=><button key={option} className={providerFilter===option?'active':''} onClick={()=>setProviderFilter(option)}>{option==='all'?'All':providerLabel(option)}</button>)}
          </div>}
          {view==='overview'&&<span className="live"><span/> LIVE MONITOR</span>}
          <button className="icon-btn" aria-label={`Switch to ${theme==='dark'?'light':'dark'} mode`} title={`Switch to ${theme==='dark'?'light':'dark'} mode`} onClick={()=>setTheme(theme==='dark'?'light':'dark')}>{theme==='dark'?<Sun size={18}/>:<Moon size={18}/>}</button>
        </div>
      </header>
      <div className="content">{view==='autopilot'?<AutopilotPage/>:view==='settings'?<ModelSettings/>:view==='workflow'?<WorkflowPage team={team} agents={agents} events={scopedEvents} onOpenActivity={role=>{setActivityRole(role);setView('activity')}}/>:view==='activity'?<ActivityPage team={team} provider={providerFilter} roles={agents.map(agent=>agent.role)} liveVersion={data.updatedAt} initialRole={activityRole}/>:<><div className="heading"><div><div className="eyebrow"><span className="eyebrow-line"/> {team==='research'?'RESEARCH OPERATIONS':'SOFTWARE OPERATIONS'}</div><h1>{team==='research'?'Research Team':'Software Team'}<span className="h1-dot">.</span></h1><p>{team==='research'?'Evidence, experiments, paper progress, and independent review.':'Real-time visibility across Codex and Antigravity agent workflows.'}</p></div><div className="updated"><Radio size={15}/> Updated {data.updatedAt?new Date(data.updatedAt*1000).toLocaleTimeString('vi-VN'):'—'}</div></div>
      <section className="metrics"><div className="metric"><div className="metric-top"><span>RECENT WORKING OBSERVATIONS</span><Activity size={17}/></div><strong>{working}<em> / {agents.length}</em></strong><small>Direct status evidence within 2 minutes</small></div><div className="metric"><div className="metric-top"><span>OBSERVED TOKENS</span><Zap size={17}/></div><strong>{fmt(input+output)}</strong><small>{fmt(input)} in · {fmt(output)} out · {providerFilter==='all'?'all monitored sessions':`${providerLabel(providerFilter)} sessions`}</small></div><div className="metric"><div className="metric-top"><span>SESSIONS DETECTED</span><Layers3 size={17}/></div><strong>{agents.filter(a=>a.threadId).length}<em> / {agents.length}</em></strong><small>Latest session per role</small></div><div className="metric"><div className="metric-top"><span>CONNECTION</span><Radio size={17}/></div><strong className="connect-word">{data.connection==='connected'?'Online':'Offline'}</strong><small>{connectedProviders.length?connectedProviders.join(' · '):'Local session logs'}</small></div></section>
      {team==='research'&&<section className="research-strip"><div><span>PAPERS</span><b>{data.research.papersFound} / {data.research.papersScreened} / {data.research.papersIncluded}</b><small>found · screened · included</small></div><div><span>DATASETS</span><b>{data.research.datasets}</b><small>registered in provenance</small></div><div><span>EXPERIMENTS</span><b>{data.research.experimentsComplete}</b><small>marked complete</small></div><div><span>PAPER SECTIONS</span><b>{data.research.sectionsComplete} / {data.research.sectionsTotal}</b><small>without unresolved markers</small></div><div><span>CITATIONS</span><b>{data.research.citationsVerified} / {data.research.citationsUnverified} / {data.research.citationsBroken}</b><small>verified · unverified · broken</small></div><div><span>REVIEW</span><b className="review-word">{data.research.reviewStatus||'NOT_REVIEWED'}</b><small title={data.research.workspace}>{data.research.workspace?'workspace connected':'awaiting research session'}</small></div></section>}
      <div className="section-title"><div><span className="section-index">01</span><h2>Agent roster</h2></div><span>{agents.length} latest observed roles · {providerFilter==='all'?'all providers':providerLabel(providerFilter)}</span></div>
      <section className={`cards ${team==='research'?'research-cards':'software-cards'}`}>{agents.map((agent,i)=>{const Icon=icons[agent.role]||Activity;const evidence=latestEvidence(agent);const observed=statusPresentation(agent);return <article className={`agent-card freshness-${observed.freshness}`} key={agent.role}><div className="agent-top"><div className={`agent-icon role-${i%7}`}><Icon size={21}/></div><div className="agent-top-badges">{agent.provider&&<span className={`provider-badge ${agent.provider}`}>{providerLabel(agent.provider)}</span>}<span className={`badge ${observed.badgeClass}`} title="Status is based on direct lifecycle evidence; silence may include a long-running command."><i/>{observed.label}</span></div></div><div className="agent-name">{agent.role}</div><div className="agent-model">{modelDisplay(agent)}</div><div className="divider"/><div className="card-label">LATEST OBSERVED TASK</div><div className="task" title={agent.task}>{agent.task||'No task observed'}</div><div className="card-label detail-label">{evidence.label}</div><div className="detail" title={evidence.text}>{evidence.source==='command'?<Terminal size={14}/>:evidence.source==='file'?<FileCode2 size={14}/>:<Activity size={14}/>}<span>{evidence.text}</span></div><div className="last-observed">Last activity {time(agent.updatedAt)}</div><div className="card-foot"><RuntimeTicker agent={agent}/><span><Zap size={13}/>{tokenDisplay(agent)}</span></div></article>})}</section>
      <div className="lower"><section className="workflow panel"><div className="panel-head"><div><span className="section-index">02</span><h2>Workflow</h2></div><span className="panel-tag">{team==='research'?'GATED FLOW':'ROUTED FLOW'}</span></div><p className="panel-sub">{team==='research'?'Brief → questions → evidence → methods → approval → experiments → freeze → paper → review → approval':'Planner → Coder (web/backend) and/or Mobile Dev (Flutter/Android/iOS) → Tester → Reviewer'}</p><div className={`flow ${team==='research'?'research-flow':''}`}>{(team==='software'?[[agents[0]],agents.filter(a=>a.role==='Coder'||a.role==='Mobile Dev'),agents.filter(a=>a.role==='Tester'),agents.filter(a=>a.role==='Reviewer')]:agents.map(a=>[a])).map((group,i,stages)=><React.Fragment key={i}><div className="flow-branch">{group.filter(Boolean).map(a=>{const Icon=icons[a.role]||Activity;const observed=statusPresentation(a);return <React.Fragment key={a.role}><div className={`flow-step ${observed.badgeClass}`}><div className="flow-icon"><Icon size={20}/></div><b>{a.role}</b><span>{observed.label}</span></div></React.Fragment>})}</div>{i<stages.length-1&&<div className="flow-arrow"><ArrowRight size={18}/></div>}</React.Fragment>)}</div><div className="flow-note"><CircleAlert size={15}/><span>{team==='research'?'Human approval gates remain manual. Status is inferred from local events and workspace artifacts.':'States are direct observations. After 2 minutes without lifecycle evidence they are marked “last observed”; a silent long-running command may still be running.'}</span></div></section><section className="activity-panel panel"><div className="panel-head"><div><span className="section-index">03</span><h2>Recent activity</h2></div><span className="panel-tag">AUTO REFRESH</span></div><div className="log-controls"><div className="search"><Search size={15}/><input value={query} onChange={e=>setQuery(e.target.value)} placeholder="Search events"/></div><select value={filter} onChange={e=>setFilter(e.target.value)} aria-label="Filter role"><option value="all">All agents</option>{agents.map(a=><option key={a.role}>{a.role}</option>)}</select></div><div className="log">{activityGroups.length?activityGroups.slice(0,30).map(group=><div className="log-row" key={group.key} title={`${providerLabel(group.provider)} · ${activityKindLabel(group.kind)} · ${group.events.length} stored event${group.events.length===1?'':'s'}`}><span className="log-time">{time(group.newestAt)}</span><span className={`provider-badge ${group.provider||'codex'}`}>{providerLabel(group.provider)}</span><span className="log-role">{group.role}</span><span className="log-text"><b>{activityKindLabel(group.kind)}</b> · {group.text}{group.events.length>1?` · ${group.events.length} events`:''}</span></div>):<div className="empty-log">No events match this profile. Codex and Antigravity events will appear here as they arrive.</div>}</div></section></div>
      <footer>Monitoring local Codex &amp; Antigravity sessions · Read only · Historical events stored locally</footer></>}</div>
    </main>
  </div>;
}
createRoot(document.getElementById('root')!).render(<App/>);
