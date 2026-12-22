import { describe, expect, it } from 'vitest';
import type { RightbarEntry, RightbarLayoutProps } from '@agistack/plugin-ui-sdk';
import { clip, intersect, place, snapshot, type LayoutState, type Seat } from './layoutGeometry';
import { layoutAccess } from './layoutAccess';
import { layoutStorage } from '../rightbar/layoutStorage';

const frame = {x:0,y:0,width:1440,height:900};
const right = {x:1000,y:0,width:440,height:900};
const overlay = {...frame,y:46,height:854};
const entry = {id:'sample:notes',locations:['right','float'],hasTitle:true} as RightbarEntry;
const state:LayoutState = {entries:[entry],storageKey:'A',sessionId:'one',saved:{layout:null,preferences:null},
  canReplace:true,targets:{right,overlay,bottom:null}};
const note:Seat = {...frame,entry:entry.id,layer:1,surface:'body',region:'overlay',tab:{id:'n',visible:true,revision:2}};
const popup = {...frame,kind:'window',order:1};

describe('layout geometry',()=>{
  it('reserves the shell strip even for a maximized floating pane',()=>{
    const result=snapshot({seats:[note],layers:[{...popup,maximized:true}]},state,true,layoutAccess(null));
    expect(result?.layers).toEqual([{...popup,...overlay}]);
    expect(intersect(result!.seats[0],right)).toEqual(right);
    expect(clip([right],[right])).toBe('inset(100%)');
    expect(clip([right],[{...right,height:48}],right)).toBe("path('M0 48h440v852h-440Z')");
  });
  it('denies overlays without a matching registered seat and disallows unregistered surfaces',()=>{
    expect(snapshot({seats:[{...note,entry:'other:notes'}],layers:[popup]},state,true))
      .toEqual({seats:[],layers:[],dragging:false});
    expect(snapshot({seats:[{...note,surface:'guide'}],layers:[popup]},state,true)?.layers).toEqual([]);
    expect(snapshot({seats:[{...note,width:Infinity}],layers:[]},state,true)).toBeUndefined();
    expect(snapshot({seats:[{...note,region:'bottom'}],layers:[]},state,true)?.seats).toEqual([]);
    expect(snapshot({seats:[note,note],layers:[]},state,true)?.seats).toHaveLength(1);
    expect(snapshot({seats:Array(257).fill(note),layers:[]},state,true)).toBeUndefined();
  });
  it('keeps live iframe nodes in mount order when seats move between regions',()=>{
    const other={...note,tab:{...note.tab,id:'second'}};
    const current={seats:[note,other],layers:[],dragging:false};
    const moved={...note,region:'right' as const,layer:0};
    expect(place(current,{...current,seats:[other,moved]}).seats).toEqual([moved,other]);
    expect(place(current,{...current,seats:[other]}).seats).toEqual([other]);
  });
  it('requires host interaction for windows, caps size and restores only the approved tab',()=>{
    const access=layoutAccess(null);
    const small={...popup,width:550,height:360};
    const choice={seats:[note],layers:[small]};
    const show=(gesture:boolean)=>snapshot(choice,state,gesture,access)?.layers.length;
    expect(show(false)).toBe(0);
    expect(snapshot({seats:[note],layers:[popup]},state,true,access)?.layers).toEqual([]);
    expect(access.present(true,true,0,false)).toBe(false);
    expect(show(true)).toBe(1);
    expect(show(false)).toBe(1);
    const forged={schema:'agistack.host-layout.1',dock:true,windows:['forged']};
    const restored=layoutAccess(access.encode(forged));
    expect(JSON.parse(restored.layout!)).toEqual(forged);
    expect(snapshot(choice,state,false,restored)?.layers).toHaveLength(1);
    expect(snapshot({...choice,seats:[{...note,tab:{...note.tab,id:'forged'}}]},state,false,restored)?.layers).toEqual([]);
    expect(snapshot({...choice,layers:[{...popup,maximized:true}]},state,false,restored)?.layers).toEqual([]);
    access.close(note.entry,note.tab.id);
    expect(show(false)).toBe(0);
  });
  it('requires a compact host panel grant before allocating the mobile overlay',()=>{
    const access=layoutAccess(null);
    const panel={seats:[],layers:[{...popup,kind:'panel'}]};
    const mobile={...state,compact:true};
    expect(snapshot(panel,mobile,false,access)?.layers).toEqual([]);
    access.navigate();
    expect(snapshot(panel,mobile,false,access)?.layers).toHaveLength(1);
    expect(snapshot(panel,state,true,access)?.layers).toEqual([]);
  });
  it('allows narrow resize handles without adding arbitrary cutouts to a tab',()=>{
    const edge={...right,width:6};
    const handles=[frame,...Array(17).fill(edge)];
    const next=snapshot({seats:[],layers:[],handles},state,false);
    expect(next?.handles).toEqual(Array(15).fill(edge));
  });
  it('admits only a single bounded menu during a gesture',()=>{
    const menu={...popup,width:240,height:120,kind:'menu'};
    expect(snapshot({seats:[],layers:[menu]},state,false)?.layers).toEqual([]);
    expect(snapshot({seats:[],layers:[menu,menu]},state,true)?.layers).toHaveLength(1);
    expect(snapshot({seats:[],layers:[{...menu,width:1000}]},state,true)?.layers).toEqual([]);
  });
});

it('persists only the selected layout and session, using the desktop bridge when supplied',()=>{
  const first={storageKey:'host-layout-A',sessionId:'one'} as RightbarLayoutProps;
  const a=layoutStorage(first);
  const b=layoutStorage({...first,sessionId:'two'});
  const c=layoutStorage({...first,storageKey:'host-layout-B'});
  a.saveLayout('{"width":300}');
  a.savePreferences('{"rows":4}');
  expect(a.layout).toBe('{"width":300}');
  expect(b.layout).toBeNull();
  expect(b.preferences).toBe(a.preferences);
  expect(c.preferences).toBeNull();
  expect(layoutStorage({...first,persisted:c})).toBe(c);
  localStorage.removeItem('agistack.rightbar.v2.["host-layout-A","one"]');
  localStorage.removeItem('agistack.rightbar.v2.["host-layout-A"]');
});
